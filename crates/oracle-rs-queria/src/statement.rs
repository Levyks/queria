//! What the text of a statement says about how to send it.

use std::collections::HashMap;

/// How the server treats a statement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatementKind {
    /// It returns rows.
    Query,
    /// It changes rows.
    Dml,
    /// It changes tables and other objects, and commits.
    Ddl,
    /// A block or a call.
    PlSql,
    /// Such as `COMMIT` and `SET`.
    Other,
}

impl StatementKind {
    /// What the first word of a statement says, after comments and parentheses.
    pub fn of(sql: &str) -> Self {
        match (Words { rest: sql, last: ' ', depth: 0 }).next() {
            Some(Token::Word(word)) => kind(word),
            // A label comes before a block.
            Some(Token::Other('<')) => StatementKind::PlSql,
            _ => StatementKind::Other,
        }
    }
}

/// What was found in a statement.
#[derive(Clone, Debug)]
pub struct Parsed {
    pub kind: StatementKind,
    /// For each value that the server expects, the parameter it comes from.
    pub binds: Vec<usize>,
    /// How many of `binds` come before `RETURNING ... INTO`. The rest are filled.
    pub sent: usize,
    /// How many parameters it has.
    pub params: usize,
}

/// `:1` is the first parameter and `:2` the second. Names count in the order they first
/// appear.
pub fn parse(sql: &str) -> Parsed {
    let mut words = Words { rest: sql, last: ' ', depth: 0 };
    let kind = StatementKind::of(sql);
    // Each name, and how many came before it.
    let mut names: HashMap<String, usize> = HashMap::new();
    let mut binds: Vec<usize> = Vec::new();
    let mut returning = false;
    let mut sent = None;
    while kind != StatementKind::Ddl
        && let Some(token) = words.next()
    {
        match token {
            Token::Bind(name) => {
                let count = names.len();
                let index = *names.entry(name.to_uppercase()).or_insert(count);
                // The server asks a block only once for each.
                if index == count || kind != StatementKind::PlSql {
                    binds.push(index);
                }
            }
            // Some functions have such a word too, in their parentheses.
            Token::Word(word) if kind == StatementKind::Dml && words.depth == 0 => {
                if word.eq_ignore_ascii_case("RETURNING") || word.eq_ignore_ascii_case("RETURN") {
                    returning = true;
                } else if returning && word.eq_ignore_ascii_case("INTO") {
                    sent.get_or_insert(binds.len());
                }
            }
            Token::Word(_) | Token::Other(_) => {}
        }
    }
    let mut params = names.len();
    // For each name, the parameter it stands for, if all of them are numbers.
    let mut numbers = vec![0; params];
    let numbered = names.iter().all(|(name, index)| match name.parse::<usize>() {
        Ok(number @ 1..) => {
            numbers[*index] = number - 1;
            true
        }
        _ => false,
    });
    if numbered {
        binds.iter_mut().for_each(|index| *index = numbers[*index]);
        params = numbers.iter().max().map_or(0, |last| last + 1);
    }
    Parsed { kind, sent: sent.unwrap_or(binds.len()), binds, params }
}

fn kind(word: &str) -> StatementKind {
    match &*word.to_ascii_uppercase() {
        "SELECT" | "WITH" => StatementKind::Query,
        "INSERT" | "UPDATE" | "DELETE" | "MERGE" => StatementKind::Dml,
        "CREATE" | "ALTER" | "DROP" | "GRANT" | "REVOKE" | "ANALYZE" | "AUDIT" | "NOAUDIT"
        | "COMMENT" | "TRUNCATE" | "RENAME" | "PURGE" | "FLASHBACK" => StatementKind::Ddl,
        "DECLARE" | "BEGIN" | "CALL" => StatementKind::PlSql,
        _ => StatementKind::Other,
    }
}

enum Token<'a> {
    Word(&'a str),
    Bind(&'a str),
    Other(char),
}

/// The words of a statement, without comments, texts and quoted names.
struct Words<'a> {
    rest: &'a str,
    /// The character before `rest`.
    last: char,
    /// How many parentheses are open.
    depth: usize,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$' | '#')
}

impl<'a> Words<'a> {
    fn cut(&mut self, length: usize) -> &'a str {
        let (cut, rest) = self.rest.split_at(length.min(self.rest.len()));
        self.last = cut.chars().next_back().unwrap_or(self.last);
        self.rest = rest;
        cut
    }

    /// Up to and with the end of something that isn't code.
    fn skip_past(&mut self, start: usize, end: &str) {
        let found = self.rest.get(start..).and_then(|rest| rest.find(end));
        self.cut(found.map_or(self.rest.len(), |at| start + at + end.len()));
    }
}

impl<'a> Iterator for Words<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        loop {
            let first = self.rest.chars().next()?;
            let second = self.rest[first.len_utf8()..].chars().next();
            match (first, second) {
                ('-', Some('-')) => self.skip_past(2, "\n"),
                ('/', Some('*')) => self.skip_past(2, "*/"),
                ('\'' | '"', _) => {
                    let mark = if first == '"' { "\"" } else { "'" };
                    self.skip_past(1, mark);
                }
                (':', Some('"')) => {
                    let end = self.rest[2..].find('"').map_or(self.rest.len(), |at| at + 3);
                    let name = self.cut(end);
                    return Some(Token::Bind(name.get(2..end - 1).unwrap_or_default()));
                }
                (':', Some(next)) if is_word(next) && self.last != ':' => {
                    let end = self.rest[1..].find(|c| !is_word(c));
                    let end = end.map_or(self.rest.len(), |at| at + 1);
                    return Some(Token::Bind(&self.cut(end)[1..]));
                }
                (c, _) if is_word(c) => {
                    let end = self.rest.find(|c| !is_word(c)).unwrap_or(self.rest.len());
                    let word = self.cut(end);
                    // `q'[it's]'`, which may have any mark in place of the brackets.
                    let quotes = ["Q", "NQ"].iter().any(|q| word.eq_ignore_ascii_case(q));
                    if quotes && let Some(mark) = self.rest.strip_prefix('\'') {
                        let mark = mark.chars().next().unwrap_or('\'');
                        let close = match mark {
                            '[' => ']',
                            '(' => ')',
                            '{' => '}',
                            '<' => '>',
                            other => other,
                        };
                        self.skip_past(1 + mark.len_utf8(), &format!("{close}'"));
                        continue;
                    }
                    return Some(Token::Word(word));
                }
                (c, _) => {
                    self.cut(c.len_utf8());
                    match c {
                        '(' => self.depth += 1,
                        ')' => self.depth = self.depth.saturating_sub(1),
                        _ => {}
                    }
                    if !(c.is_whitespace() || c == '(') {
                        return Some(Token::Other(c));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        for (sql, expected) in [
            ("select 1 from dual", StatementKind::Query),
            ("-- it's\n /* a */ ( SELECT 1 FROM dual)", StatementKind::Query),
            ("with x as (select 1 a from dual) select * from x", StatementKind::Query),
            ("MERGE INTO a", StatementKind::Dml),
            ("create table a (b number)", StatementKind::Ddl),
            ("<<again>> begin null; end;", StatementKind::PlSql),
            ("COMMIT", StatementKind::Other),
            ("", StatementKind::Other),
        ] {
            assert_eq!(parse(sql).kind, expected, "{sql}");
        }
    }

    #[test]
    fn binds() {
        let binds = |sql: &str| {
            let parsed = parse(sql);
            (parsed.binds, parsed.params)
        };
        assert_eq!(binds("select :1, :2 from dual where :1 = :3"), (vec![0, 1, 0, 2], 3));
        assert_eq!(binds("select :b, :a, :B from dual"), (vec![0, 1, 0], 2));
        assert_eq!(binds("begin :b := :a; :B := 1; end;"), (vec![0, 1], 2));
        assert_eq!(binds("select ':1', q'[:2']', nq'!it's :3!', \":4\" from dual"), (vec![], 0));
        assert_eq!(binds("select 1 -- :1\n, /* :2 */ :\"x y\" from dual"), (vec![0], 1));
        assert_eq!(binds("create trigger a before insert on b begin :new.x := 1; end;").1, 0);
        assert_eq!(binds("select 'é' || :é from dual"), (vec![0], 1));
        assert_eq!(binds("select 'open :1"), (vec![], 0));
    }

    #[test]
    fn many_binds() {
        let start = std::time::Instant::now();
        let names: Vec<_> = (0..60_000).map(|i| format!(":n{i}")).collect();
        let parsed = parse(&format!("select {} from dual", names.join(",")));
        assert_eq!((parsed.params, parsed.binds[59_999]), (60_000, 59_999));
        assert!(start.elapsed().as_millis() < 1000, "{:?}", start.elapsed());
    }

    #[test]
    fn returned() {
        let parsed = parse("insert into a (b) values (:1) returning id, b into :2, :3");
        assert_eq!((parsed.sent, parsed.binds.len(), parsed.params), (1, 3, 3));
        let parsed = parse("update a set b = json_value(:1, '$' returning number) where c = :2");
        assert_eq!((parsed.sent, parsed.binds.len()), (2, 2));
        let parsed = parse("insert all when f(:1 returning x) = 1 then into a values (:2) select");
        assert_eq!((parsed.sent, parsed.binds.len()), (2, 2));
        let parsed = parse("insert into returning_x values (:1, :2)");
        assert_eq!((parsed.sent, parsed.binds.len()), (2, 2));
    }
}
