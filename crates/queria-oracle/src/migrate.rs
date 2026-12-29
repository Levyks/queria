use oracle_thin::{Connection, StatementKind, Value};
use queria::migrate::{Applied, needed, sorted};
use queria::{Error, Migration, Result, Statement};

use crate::Db;
use crate::connect::{Effect, effect};
use crate::convert::error;

/// Puts SQL files into the program. Paths are relative to the file this is in.
///
/// `queria generate` writes this list, so a new file can't be forgotten.
#[macro_export]
macro_rules! migrations {
    ($($path:literal),* $(,)?) => {
        &[$($crate::Migration { name: $path, sql: include_str!($path) }),*]
    };
}

impl Db {
    /// Applies the migrations this database doesn't have yet, and returns how many. Several
    /// programs may do this at once: one does the work while the others wait.
    ///
    /// Statements end with `;`. As in SQL*Plus, a block and everything that contains one, such as
    /// `CREATE TRIGGER`, ends with a line that has only `/`.
    ///
    /// Oracle saves after every statement such as `CREATE TABLE`, so a file can stop halfway.
    /// That is an error the next time, as a person must look. A file that only changes rows is
    /// saved as a whole, or not at all.
    ///
    /// Changing a file that was applied is an error.
    pub async fn migrate(&self, migrations: &[Migration<'_>]) -> Result<usize> {
        let mut files = Vec::with_capacity(migrations.len());
        for (version, migration) in sorted(migrations)? {
            let parts = split(migration.sql).map_err(|(line, message)| {
                Error::Migration(format!("`{}`, line {line}: {message}", migration.file()))
            })?;
            files.push(File { version, migration, parts });
        }
        // Not from the pool, which may have only one, and because of what the files do with it.
        let connection = self.separate().await?;
        let history = History::find(&connection).await?;
        if history.is_complete(&connection, &files).await? {
            // The usual case, in which nobody has to be waited for.
            let _ = connection.close().await;
            return Ok(0);
        }
        let lock = self.separate().await?;
        history.lock(&connection, &lock).await?;
        let result = history.apply(self, connection, &files).await;
        // This gives up the lock.
        let _ = lock.close().await;
        result
    }
}

struct File<'m> {
    version: i64,
    migration: &'m Migration<'m>,
    parts: Vec<Part<'m>>,
}

/// One statement of a file.
#[derive(Debug, PartialEq)]
struct Part<'m> {
    sql: &'m str,
    /// Where it starts in the file, counting from 1.
    line: usize,
}

/// The table that tells which files were applied.
struct History {
    /// With its schema, because a file may change the current one.
    table: String,
    exists: bool,
}

impl History {
    async fn find(connection: &Connection) -> Result<Self> {
        let sql = "SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA'),
                          (SELECT COUNT(*) FROM all_tables
                           WHERE owner = SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')
                               AND table_name = 'QUERIA_MIGRATIONS')
                   FROM dual";
        let result = connection.execute(sql, &[]).await.map_err(error)?;
        let row = &result.rows[0];
        let owner = row[0].as_str().unwrap_or_default().replace('"', "\"\"");
        let table = format!("\"{owner}\".QUERIA_MIGRATIONS");
        Ok(History { table, exists: row[1].as_i64() == Some(1) })
    }

    async fn applied(&self, connection: &Connection) -> Result<Vec<Applied>> {
        let sql = format!(
            "SELECT version, name, checksum, finished FROM {} ORDER BY version",
            self.table
        );
        let mut result = connection.execute(&sql, &[]).await.map_err(error)?;
        let mut applied = Vec::new();
        loop {
            applied.extend(result.rows.iter().map(|row| Applied {
                version: row[0].as_i64().unwrap_or_default(),
                name: row[1].as_str().unwrap_or_default().to_owned(),
                checksum: row[2].as_str().unwrap_or_default().to_owned(),
                finished: row[3].as_i64() == Some(1),
            }));
            if !result.has_more_rows {
                return Ok(applied);
            }
            result = connection.fetch_more(&result, result.next_fetch()).await.map_err(error)?;
        }
    }

    /// Whether nothing is missing. One that isn't finished may be running right now.
    async fn is_complete(&self, connection: &Connection, files: &[File<'_>]) -> Result<bool> {
        if !self.exists {
            return Ok(files.is_empty());
        }
        let applied = self.applied(connection).await?;
        if applied.iter().any(|a| !a.finished) {
            return Ok(false);
        }
        for file in files {
            if needed(file.version, file.migration, &applied)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Waits until no other program runs migrations. `lock` adds a row that is never saved, and
    /// whoever adds the same one has to wait until it is gone. That needs no privilege, survives
    /// `CREATE TABLE` on the other connection, and ends when the program does.
    async fn lock(&self, connection: &Connection, lock: &Connection) -> Result<()> {
        const EXISTS: u32 = 955;
        if !self.exists {
            let sql = format!(
                "CREATE TABLE {} (
                    version NUMBER(19) PRIMARY KEY,
                    name VARCHAR2(255 CHAR) NOT NULL,
                    checksum CHAR(16) NOT NULL,
                    finished NUMBER(1) NOT NULL
                )",
                self.table
            );
            match connection.execute(&sql, &[]).await {
                // Another program was quicker.
                Err(e) if e.code() == Some(EXISTS) => {}
                result => result.map(drop).map_err(error)?,
            }
        }
        let sql = format!("INSERT INTO {} VALUES (-1, 'running', 'running', 0)", self.table);
        lock.execute(&sql, &[]).await.map(drop).map_err(error)
    }

    async fn apply(
        &self,
        db: &Db,
        mut connection: Connection,
        files: &[File<'_>],
    ) -> Result<usize> {
        let applied = self.applied(&connection).await?;
        let mut missing = Vec::new();
        for file in files {
            if needed(file.version, file.migration, &applied)? {
                missing.push(file);
            }
        }
        for file in &missing {
            let result = self.apply_file(&connection, file).await;
            db.expect_change();
            result?;
            let changes = |part: &Part<'_>| {
                effect(&Statement::new(part.sql.to_owned(), Vec::new())) > Effect::Nothing
            };
            if file.parts.iter().any(changes) {
                // Settings of one file aren't for the next.
                let used = std::mem::replace(&mut connection, db.separate().await?);
                let _ = used.close().await;
            }
        }
        let _ = connection.close().await;
        Ok(missing.len())
    }

    async fn apply_file(&self, connection: &Connection, file: &File<'_>) -> Result<()> {
        let kind = |part: &Part<'_>| StatementKind::of(part.sql);
        // Then everything is one transaction.
        let only_rows = file
            .parts
            .iter()
            .all(|part| matches!(kind(part), StatementKind::Dml | StatementKind::Query));
        let row = [
            Value::Integer(file.version),
            file.migration.file().into(),
            file.migration.checksum().into(),
            Value::Integer(only_rows.into()),
        ];
        let insert = format!("INSERT INTO {} VALUES (:1, :2, :3, :4)", self.table);
        connection.execute(&insert, &row).await.map_err(error)?;
        if !only_rows {
            connection.commit().await.map_err(error)?;
        }
        for (i, part) in file.parts.iter().enumerate() {
            let result = connection.execute(part.sql, &[]).await;
            let failed = match result {
                Ok(result) if result.compilation_errors => {
                    Some(compilation_errors(connection, part).await?)
                }
                Ok(_) => None,
                Err(e) => Some((i > 0 || kind(part) == StatementKind::PlSql, explain(part, e))),
            };
            let Some((halfway, message)) = failed else { continue };
            // What isn't saved yet is undone, also when this fails.
            let _ = connection.rollback().await;
            if !only_rows && !halfway {
                // Nothing happened, so there is nothing to repair.
                let delete = format!("DELETE FROM {} WHERE version = :1", self.table);
                connection.execute(&delete, &row[..1]).await.map_err(error)?;
                connection.commit().await.map_err(error)?;
            }
            return Err(Error::Migration(format!("`{}`, {message}", file.migration.file())));
        }
        if !only_rows {
            let update = format!("UPDATE {} SET finished = 1 WHERE version = :1", self.table);
            connection.execute(&update, &row[..1]).await.map_err(error)?;
        }
        let end =
            |e| Error::Migration(format!("`{}`, at its end: {}", file.migration.file(), error(e)));
        connection.commit().await.map_err(end)
    }
}

/// Where a statement went wrong.
fn explain(part: &Part<'_>, e: oracle_thin::Error) -> String {
    let position = match &e {
        oracle_thin::Error::Oracle(e) => e.position.unwrap_or_default(),
        _ => 0,
    };
    let before = part.sql.as_bytes().get(..position).unwrap_or_default();
    let line = part.line + before.iter().filter(|b| **b == b'\n').count();
    format!("line {line}: {}", error(e))
}

/// Why a procedure or the like can't run. It was made nevertheless.
async fn compilation_errors(connection: &Connection, part: &Part<'_>) -> Result<(bool, String)> {
    let sql = "SELECT line, text FROM user_errors
               WHERE attribute = 'ERROR' AND name = :1
               ORDER BY sequence FETCH NEXT 1 ROWS ONLY";
    let name = [created(part.sql).into()];
    let result = connection.execute(sql, &name).await.map_err(error)?;
    let message = match result.rows.first() {
        Some(row) => {
            let line = row[0].as_i64().and_then(|line| usize::try_from(line).ok()).unwrap_or(1);
            let text = row[1].as_str().unwrap_or_default().trim();
            format!("line {}: {text}", part.line + line.max(1) - 1)
        }
        None => format!("line {}: it was made, but has mistakes", part.line),
    };
    Ok((true, message))
}

/// The name in `CREATE OR REPLACE PACKAGE BODY lab.name`, as the database has it.
fn created(sql: &str) -> String {
    let before = [
        "CREATE",
        "OR",
        "REPLACE",
        "EDITIONABLE",
        "NONEDITIONABLE",
        "TRIGGER",
        "PROCEDURE",
        "FUNCTION",
        "PACKAGE",
        "TYPE",
        "BODY",
        "IF",
        "NOT",
        "EXISTS",
    ];
    let mut rest = sql;
    loop {
        rest = rest.trim_start();
        let end = rest.find(|c: char| !(c.is_alphanumeric() || "_$#".contains(c)));
        let word = &rest[..end.unwrap_or(rest.len())];
        if before.iter().any(|w| w.eq_ignore_ascii_case(word)) {
            rest = &rest[word.len()..];
            continue;
        }
        let quoted = rest.strip_prefix('"').and_then(|rest| rest.split_once('"'));
        let (name, after) = match quoted {
            Some((name, after)) => (name.to_owned(), after),
            None => (word.to_uppercase(), &rest[word.len()..]),
        };
        match after.trim_start().strip_prefix('.') {
            Some(after) => rest = after,
            None => return name,
        }
    }
}

/// Separates the statements of a file. Fails with a line and what is wrong there.
fn split(script: &str) -> Result<Vec<Part<'_>>, (usize, String)> {
    let mut parts = Vec::new();
    // Some editors start a file with this mark, which isn't SQL.
    let script = script.strip_prefix('\u{feff}').unwrap_or(script);
    let line_at = |at: usize| script[..at].bytes().filter(|b| *b == b'\n').count() + 1;
    let mut at = 0;
    // Where the statement started, once it has more than spaces and comments.
    let mut start = None;
    // Its first words, until it is known whether it has a block.
    let mut words: Vec<String> = Vec::new();
    let mut block = None;
    let mut add = |start: usize, end: usize| {
        let sql = script[start..end].trim_end();
        parts.push(Part { sql, line: line_at(start) });
    };
    while let Some(c) = script[at..].chars().next() {
        let rest = &script[at..];
        let alone = |rest: &str| {
            let line = rest.lines().next().unwrap_or_default();
            let before = script[..at].rsplit('\n').next().unwrap_or_default();
            line.trim_end() == "/" && before.trim().is_empty()
        };
        let skip_past = |from: usize, end: &str, what: &str| {
            let found = rest.get(from..).and_then(|rest| rest.find(end));
            let found = found.map(|i| at + from + i + end.len());
            found.ok_or_else(|| (line_at(at), format!("{what} isn't closed")))
        };
        if c == '/' && alone(rest) {
            // After a statement with `;` it would run that again, which nobody means.
            if let Some(start) = start.take() {
                add(start, at);
            }
            (words, block) = (Vec::new(), None);
            at += 1;
        } else if c.is_whitespace() {
            at += c.len_utf8();
        } else if rest.starts_with("--") {
            at += rest.find('\n').unwrap_or(rest.len());
        } else if rest.starts_with("/*") {
            at = skip_past(2, "*/", "a comment")?;
        } else if c == ';' && block != Some(true) {
            if let Some(start) = start.take() {
                add(start, at);
            }
            (words, block) = (Vec::new(), None);
            at += 1;
        } else {
            start.get_or_insert(at);
            let word_end = rest.find(|c: char| !(c.is_alphanumeric() || "_$#".contains(c)));
            let word = &rest[..word_end.unwrap_or(rest.len())];
            let after = &rest[word.len()..];
            if (word.eq_ignore_ascii_case("q") || word.eq_ignore_ascii_case("nq"))
                && let Some(mark) = after.strip_prefix('\'').and_then(|rest| rest.chars().next())
            {
                let close = match mark {
                    '[' => ']',
                    '(' => ')',
                    '{' => '}',
                    '<' => '>',
                    other => other,
                };
                let from = word.len() + 1 + mark.len_utf8();
                at = skip_past(from, &format!("{close}'"), "a text")?;
            } else if !word.is_empty() {
                if block != Some(true) {
                    words.push(word.to_ascii_uppercase());
                    block = has_block(&words);
                }
                at += word.len();
            } else if c == '\'' || c == '"' {
                let what = if c == '"' { "a name" } else { "a text" };
                at = skip_past(1, if c == '"' { "\"" } else { "'" }, what)?;
            } else {
                if rest.starts_with("<<") && words.is_empty() {
                    block = Some(true);
                }
                at += c.len_utf8();
            }
        }
    }
    if let Some(start) = start {
        add(start, script.len());
    }
    Ok(parts)
}

/// Whether a statement that starts with these words has semicolons inside. `None` if more words
/// have to tell.
fn has_block(words: &[String]) -> Option<bool> {
    // Any statement can have a query with functions of its own.
    if let [.., with, what] = words
        && with == "WITH"
        && matches!(&**what, "FUNCTION" | "PROCEDURE")
    {
        return Some(true);
    }
    let mut words = words.iter().map(String::as_str);
    match words.next()? {
        "BEGIN" | "DECLARE" => Some(true),
        "CREATE" => {
            let before = [
                "OR",
                "REPLACE",
                "AND",
                "RESOLVE",
                "COMPILE",
                "NOFORCE",
                "EDITIONABLE",
                "NONEDITIONABLE",
            ];
            let what = words.find(|word| !before.contains(word));
            Some(matches!(
                what?,
                "TRIGGER" | "PROCEDURE" | "FUNCTION" | "PACKAGE" | "TYPE" | "JAVA"
            ))
        }
        _ => Some(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(created("create trigger t before insert"), "T");
        assert_eq!(created("CREATE OR REPLACE EDITIONABLE PACKAGE BODY lab.\"Mixed\" AS"), "Mixed");
        assert_eq!(created("create function\n  add_tax(a number)"), "ADD_TAX");
    }

    #[test]
    fn splits() {
        let split = |script: &str| -> Vec<(usize, String)> {
            let parts = split(script).unwrap();
            parts.into_iter().map(|part| (part.line, part.sql.to_owned())).collect()
        };
        let parts = |list: &[(usize, &str)]| -> Vec<_> {
            list.iter().map(|(line, sql)| (*line, (*sql).to_owned())).collect()
        };
        assert_eq!(split("a; b ;; c"), parts(&[(1, "a"), (1, "b"), (1, "c")]));
        assert_eq!(
            split("\u{feff}-- x; y\n\na\n;\n/* ; */ b -- end"),
            parts(&[(3, "a"), (5, "b -- end")])
        );
        assert_eq!(
            split("i ('a;b', 'it''s;', q'[it's;]', NQ'!;!', \"n;m\");\nj"),
            parts(&[(1, "i ('a;b', 'it''s;', q'[it's;]', NQ'!;!', \"n;m\")"), (2, "j")])
        );
        let trigger = "create or replace trigger t before insert on a for each row\nbegin\n  \
                       :new.b := 4 / 2; -- half\nend;";
        assert_eq!(
            split(&format!("a;\n{trigger}\n/\nb;")),
            parts(&[(1, "a"), (2, trigger), (7, "b")])
        );
        assert_eq!(
            split("BEGIN a; END;\n /\t\n\nDECLARE x; BEGIN y; END;"),
            parts(&[(1, "BEGIN a; END;"), (4, "DECLARE x; BEGIN y; END;")])
        );
        assert_eq!(split("a;\n/\nb\n/\n"), parts(&[(1, "a"), (3, "b")]));
        assert_eq!(
            split("create table type (a number); b"),
            parts(&[(1, "create table type (a number)"), (1, "b"),])
        );
        for sql in [
            "create or replace view v as with function f return number is begin return 1; end;\n\
             select f() a from dual",
            "insert /*+ with_plsql */ into a with function f return number is begin return 1; end;\n\
             select f() from dual",
            "with procedure p is begin null; end; select 1 from dual",
            "create or replace and compile java source named \"A\" as\nclass A { int a; int b; }",
        ] {
            assert_eq!(split(&format!("{sql}\n/\nb;")).len(), 2, "{sql}");
        }
        assert_eq!(split("create table a (b number, function number); c;").len(), 2);
        assert_eq!(
            split("create materialized view a with rowid as select 1 from dual; c").len(),
            2
        );
        assert_eq!(split("select 4 / 2 from dual;"), parts(&[(1, "select 4 / 2 from dual")]));
        assert_eq!(split("<<x>> begin a; end;\n/"), parts(&[(1, "<<x>> begin a; end;")]));
        assert!(split("-- nothing\n;").is_empty());
        let error = |script: &str| super::split(script).unwrap_err();
        assert_eq!(error("a;\nselect 'b"), (2, "a text isn't closed".to_owned()));
        assert_eq!(error("\n\n/* b"), (3, "a comment isn't closed".to_owned()));
    }
}
