//! Running migrations.

use std::collections::VecDeque;

use queria::migrate::{Applied, needed, sorted};
use queria::{Cells, Error, Migration, Result, Statement, Task, Value};

/// Applies the migrations a database doesn't have yet, and returns how many.
///
/// One that failed halfway is an error the next time: MySQL can't undo a statement such as
/// `CREATE TABLE`, so a person must look.
pub struct Migrate<'m> {
    files: Vec<File<'m>>,
    applied: Vec<Applied>,
    step: Step,
    /// Statements left, with what to say if one fails.
    queue: VecDeque<(Statement, String)>,
    doing: String,
    count: usize,
}

struct File<'m> {
    version: i64,
    migration: &'m Migration<'m>,
    statements: Vec<String>,
}

#[derive(PartialEq)]
enum Step {
    Create,
    Read,
    Plan,
    Apply,
}

impl<'m> Migrate<'m> {
    /// `split` separates the statements of a file, such as [`split_statements`].
    pub fn new(
        migrations: &'m [Migration<'m>],
        split: impl Fn(&str) -> Result<Vec<String>>,
    ) -> Result<Self> {
        let mut files = Vec::with_capacity(migrations.len());
        for (version, migration) in sorted(migrations)? {
            let statements = split(migration.sql).map_err(|e| {
                Error::Migration(format!("`{}` can't be read: {e}", migration.file()))
            })?;
            files.push(File { version, migration, statements });
        }
        Ok(Migrate {
            files,
            applied: Vec::new(),
            step: Step::Create,
            queue: VecDeque::new(),
            doing: "reading queria_migrations".to_owned(),
            count: 0,
        })
    }

    fn plan(&mut self) -> Result<()> {
        for File { version, migration, statements } in &self.files {
            if !needed(*version, migration, &self.applied)? {
                continue;
            }
            let file = migration.file();
            let mut add = |sql: &str, params: Vec<Value>, step: String| {
                let doing = format!("`{file}`, {step}");
                self.queue.push_back((Statement::new(sql.to_owned(), params), doing));
            };
            let row = vec![
                Value::Int(*version),
                Value::Text(file.to_owned()),
                Value::Text(migration.checksum()),
            ];
            add("INSERT INTO queria_migrations VALUES (?, ?, ?, 0)", row, "starting".to_owned());
            for (i, statement) in statements.iter().enumerate() {
                add(statement, Vec::new(), format!("statement {}", i + 1));
            }
            let done = "UPDATE queria_migrations SET finished = 1 WHERE version = ?";
            add(done, vec![Value::Int(*version)], "finishing".to_owned());
            self.count += 1;
        }
        Ok(())
    }
}

impl Task for Migrate<'_> {
    type Output = usize;

    fn next(&mut self) -> Result<Option<Statement>> {
        let sql = match self.step {
            Step::Create => {
                self.step = Step::Read;
                "CREATE TABLE IF NOT EXISTS queria_migrations (
                    version BIGINT PRIMARY KEY,
                    name VARCHAR(255) NOT NULL,
                    checksum CHAR(16) NOT NULL,
                    finished TINYINT(1) NOT NULL
                )"
            }
            Step::Read => {
                self.step = Step::Plan;
                "SELECT version, name, checksum, finished FROM queria_migrations ORDER BY version"
            }
            Step::Plan | Step::Apply => {
                if self.step == Step::Plan {
                    self.plan()?;
                    self.step = Step::Apply;
                }
                let Some((statement, doing)) = self.queue.pop_front() else {
                    return Ok(None);
                };
                self.doing = doing;
                return Ok(Some(statement));
            }
        };
        Ok(Some(Statement::new(sql.to_owned(), Vec::new())))
    }

    fn row(&mut self, cells: &mut Cells<'_>) -> Result<bool> {
        // A migration may contain a `SELECT` too.
        if self.step == Step::Plan {
            self.applied.push(Applied {
                version: cells.read("version")?,
                name: cells.read("name")?,
                checksum: cells.read("checksum")?,
                finished: cells.read("finished")?,
            });
        }
        Ok(true)
    }

    fn failed(&self, error: Error) -> Error {
        match error {
            Error::Database(_) => Error::Migration(format!("{}: {error}", self.doing)),
            other => other,
        }
    }

    fn finish(self) -> Result<usize> {
        Ok(self.count)
    }
}

/// Separates a script at its semicolons, leaving alone the ones in text, names and
/// comments. As in the `mysql` program, a `DELIMITER` line changes the separator, which
/// stored procedures and triggers need.
pub fn split_statements(script: &str) -> Result<Vec<String>> {
    let mut statements = Vec::new();
    let mut separator = ";".to_owned();
    let mut current = String::new();
    // Whether `current` has more than spaces and comments.
    let mut content = false;
    let mut rest = script;
    while let Some(c) = rest.chars().next() {
        if !content && at_line_start(script, rest) {
            let line = rest.lines().next().unwrap_or_default();
            let mut words = line.split_whitespace();
            if words.next().is_some_and(|w| w.eq_ignore_ascii_case("DELIMITER")) {
                separator = words.next().unwrap_or(";").to_owned();
                rest = &rest[line.len()..];
                continue;
            }
        }
        if rest.starts_with(separator.as_str()) {
            if content {
                statements.push(current.trim().to_owned());
            }
            current.clear();
            content = false;
            rest = &rest[separator.len()..];
            continue;
        }
        let comment = match c {
            '#' => Some(line_length(rest)),
            '-' if rest.starts_with("--") && rest[2..].starts_with([' ', '\t', '\r', '\n']) => {
                Some(line_length(rest))
            }
            '/' if rest.starts_with("/*") => match rest.find("*/") {
                Some(end) => Some(end + 2),
                None => return Err(Error::Migration("a comment isn't closed".to_owned())),
            },
            _ => None,
        };
        let length = match (comment, c) {
            // `/*! ... */` is code for MySQL.
            (Some(length), _) => {
                content |= rest.starts_with("/*!");
                length
            }
            (None, '\'' | '"' | '`') => {
                content = true;
                quoted_length(rest, c)?
            }
            _ => {
                content |= !c.is_whitespace();
                c.len_utf8()
            }
        };
        current.push_str(&rest[..length]);
        rest = &rest[length..];
    }
    if content {
        statements.push(current.trim().to_owned());
    }
    Ok(statements)
}

fn at_line_start(script: &str, rest: &str) -> bool {
    let before = &script[..script.len() - rest.len()];
    before.is_empty() || before.ends_with('\n')
}

fn line_length(rest: &str) -> usize {
    rest.find('\n').unwrap_or(rest.len())
}

/// The length of a quoted text or name, quotes included. A doubled quote needs no care: it
/// ends one text and starts another.
fn quoted_length(rest: &str, quote: char) -> Result<usize> {
    let mut chars = rest.char_indices().skip(1);
    while let Some((i, c)) = chars.next() {
        if c == '\\' && quote != '`' {
            chars.next();
        } else if c == quote {
            return Ok(i + 1);
        }
    }
    Err(Error::Migration(format!("a {quote} isn't closed")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits() {
        let split = |script: &str| split_statements(script).unwrap();
        assert_eq!(split("a; b ;; c"), ["a", "b", "c"]);
        assert_eq!(split("-- x; y\na; # z;\n/* ; */ b"), ["-- x; y\na", "# z;\n/* ; */ b"]);
        assert_eq!(
            split("i ('a;b', 'it''s;', 'q\\';', `n;m`); j"),
            ["i ('a;b', 'it''s;', 'q\\';', `n;m`)", "j"]
        );
        assert_eq!(split("a;\n-- the end"), ["a"]);
        assert_eq!(split("DELIMITER //\nBEGIN x; END//\nDELIMITER ;\nb;"), ["BEGIN x; END", "b"]);
        assert_eq!(split("select 5--1; b"), ["select 5--1", "b"]);
        assert!(split_statements("select 'a").is_err());
    }
}
