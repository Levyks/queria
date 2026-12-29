//! A statement as the server gets it: a call of `sp_executesql`, which keeps the plan for the
//! next call with the same text and types.

use std::fmt::Write as _;

use queria::{Kind, Result, Statement, Value};
use tiberius::{ColumnData, Command};

use crate::convert::{Raw, param, widest, write_json};
use crate::dialect::UNLESS_IT_EXISTS;

/// The parameter that adds up the rows of a statement that runs several times.
const COUNT: &str = "@count";

/// What the server gets.
#[derive(Debug)]
pub struct Call<'a> {
    pub sql: String,
    /// The types of the parameters.
    pub types: String,
    params: Vec<ColumnData<'a>>,
    /// It adds up its rows in a parameter that comes back.
    pub counts: bool,
    /// The name of a savepoint to make first.
    savepoint: Option<&'a str>,
}

impl<'a> Call<'a> {
    /// A `savepoint` goes with it. With `into`, what the statement returns takes the way around
    /// a table, as it has to for a table with triggers.
    pub fn new(statement: &'a Statement, savepoint: Option<&'a str>, into: bool) -> Result<Self> {
        let Statement { sql, output, .. } = statement;
        let output = output.as_ref().filter(|_| into);
        // `start` and `end` stand outside of a loop.
        let (mut start, mut end) = (String::new(), String::new());
        if savepoint.is_some() {
            // As a parameter, so that the text is the same for every name.
            start.push_str("SAVE TRANSACTION @savepoint; ");
        }
        // The end of `TRY` forgets how many rows there were.
        let inside = sql.strip_suffix(UNLESS_IT_EXISTS[1]);
        let counted = inside
            .map(|insert| format!("{insert}; SET {COUNT} += @@ROWCOUNT{}", UNLESS_IT_EXISTS[1]));
        let sql = counted.as_ref().unwrap_or(sql);
        let body = match output {
            None => sql.clone(),
            Some(output) => {
                let (list, rest) = sql.split_at(output.end);
                start.push_str("DECLARE @output TABLE (");
                end.push_str("; SELECT ");
                for (i, kind) in output.kinds.iter().enumerate() {
                    let comma = if i > 0 { ", " } else { "" };
                    let _ = write!(start, "{comma}c{i} {}", column_type(*kind));
                    let _ = write!(end, "{comma}c{i}");
                }
                start.push_str("); ");
                end.push_str(" FROM @output");
                format!("{list} INTO @output{rest}")
            }
        };
        if !statement.repeat.is_empty() {
            return repeated(statement, savepoint, &start, &body, &end);
        }
        let mut call = Call {
            sql: format!("{start}{body}{end}"),
            types: String::new(),
            params: Vec::with_capacity(statement.params.len()),
            counts: counted.is_some(),
            savepoint,
        };
        for (i, value) in statement.params.iter().enumerate() {
            let param = param(value, statement.kinds.get(i).copied())?;
            let comma = if i > 0 { ", " } else { "" };
            let _ = write!(call.types, "{comma}@P{} {}", i + 1, param.ty);
            call.params.push(param.data);
        }
        if call.counts {
            let comma = if call.types.is_empty() { "" } else { ", " };
            let _ = write!(call.types, "{comma}{COUNT} BIGINT OUTPUT");
        }
        Ok(call)
    }

    pub fn into_command(mut self) -> Command<'a> {
        if self.savepoint.is_some() {
            let comma = if self.types.is_empty() { "" } else { ", " };
            let _ = write!(self.types, "{comma}@savepoint VARCHAR(32)");
        }
        let mut command = Command::new("sp_executesql");
        // A parameter without a name is known by its place.
        command.bind_param("", Raw(ColumnData::String(Some(self.sql.into()))));
        if !self.types.is_empty() {
            command.bind_param("", Raw(ColumnData::String(Some(self.types.into()))));
        }
        for param in self.params {
            command.bind_param("", Raw(param));
        }
        if self.counts {
            command.bind_out_param("", Raw(ColumnData::I64(Some(0))));
        }
        if let Some(savepoint) = self.savepoint {
            command.bind_param("", Raw(ColumnData::String(Some(savepoint.into()))));
        }
        command
    }
}

/// The type of a column that keeps what a statement returns. `SQL_VARIANT` remembers the exact
/// type of each value, such as the places of a decimal number, but not of long ones.
fn column_type(kind: Option<Kind>) -> &'static str {
    match kind {
        Some(Kind::Text | Kind::Json | Kind::Named(_)) => "NVARCHAR(MAX)",
        Some(Kind::Bytes) => "VARBINARY(MAX)",
        _ => "SQL_VARIANT",
    }
}

/// Runs a statement for each list of its parameters, one after the other. They go as one
/// parameter, so there is one trip and one plan for any number of them.
fn repeated<'a>(
    statement: &Statement,
    savepoint: Option<&'a str>,
    start: &str,
    body: &str,
    end: &str,
) -> Result<Call<'a>> {
    let lists = || std::iter::once(&statement.params).chain(&statement.repeat);
    let mut json = String::from("[");
    for (i, list) in lists().enumerate() {
        json.push_str(if i > 0 { ",[" } else { "[" });
        for value in list {
            write_json(value, &mut json)?;
            json.push(',');
        }
        // Its place, as a query doesn't promise any order by itself.
        let _ = write!(json, "{i}]");
    }
    json.push(']');

    let (mut variables, mut columns) = (String::new(), String::new());
    let (mut names, mut into) = (String::new(), String::new());
    let count = statement.params.len();
    for i in 0..count {
        let kind = statement.kinds.get(i).copied().unwrap_or(Kind::Text);
        let ty = widest(kind, lists().filter_map(|list: &Vec<Value>| list.get(i)));
        let _ = write!(variables, ", @P{} {ty}", i + 1);
        let _ = write!(columns, "c{i} {ty} '$[{i}]', ");
        let _ = write!(names, "c{i}, ");
        let _ = write!(into, "@P{}, ", i + 1);
    }
    // After an error the rest would go on, only to be undone.
    let sql = format!(
        "SET NOCOUNT ON; {start}DECLARE @error INT, @place INT{variables}; \
         DECLARE each_row CURSOR LOCAL FAST_FORWARD FOR SELECT {names}place \
         FROM OPENJSON(@rows) WITH ({columns}place INT '$[{count}]') ORDER BY place; \
         OPEN each_row; FETCH NEXT FROM each_row INTO {into}@place; \
         WHILE @@FETCH_STATUS = 0 BEGIN {body}; \
         SELECT @error = @@ERROR, {COUNT} += @@ROWCOUNT; IF @error <> 0 RETURN; \
         FETCH NEXT FROM each_row INTO {into}@place; END{end}"
    );
    Ok(Call {
        sql,
        types: format!("@rows NVARCHAR(MAX), {COUNT} BIGINT OUTPUT"),
        params: vec![ColumnData::String(Some(json.into()))],
        counts: true,
        savepoint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn statement(sql: &str, params: Vec<Value>) -> Statement {
        Statement::new(sql.to_owned(), params)
    }

    #[test]
    fn types_beside_the_sql() {
        let mut one = statement("x", vec![Value::Int(1), Value::Text("a".into()), Value::Null]);
        one.kinds = vec![Kind::Int, Kind::Text, Kind::Bytes];
        let call = Call::new(&one, Some("a"), false).unwrap();
        assert_eq!(call.sql, "SAVE TRANSACTION @savepoint; x");
        assert_eq!(call.types, "@P1 BIGINT, @P2 VARCHAR(8000), @P3 VARBINARY(8000)");
    }

    #[test]
    fn around_a_table() {
        let mut one = statement("INSERT a OUTPUT INSERTED.b, INSERTED.c VALUES (1)", vec![]);
        let end = one.sql.find(" VALUES").unwrap();
        one.output = Some(queria::Output { table: "a", end, kinds: vec![Some(Kind::Text), None] });
        assert_eq!(Call::new(&one, None, false).unwrap().sql, one.sql);
        assert_eq!(
            Call::new(&one, None, true).unwrap().sql,
            "DECLARE @output TABLE (c0 NVARCHAR(MAX), c1 SQL_VARIANT); \
             INSERT a OUTPUT INSERTED.b, INSERTED.c INTO @output VALUES (1); \
             SELECT c0, c1 FROM @output"
        );
    }

    #[test]
    fn one_call_for_many_rows() {
        let mut many = statement("x", vec![Value::Text("a".into())]);
        many.kinds = vec![Kind::Text];
        many.repeat = vec![vec![Value::Text("ç".into())], vec![Value::Null]];
        let call = Call::new(&many, None, false).unwrap();
        assert!(
            call.sql.contains("DECLARE @error INT, @place INT, @P1 NVARCHAR(4000); "),
            "{}",
            call.sql
        );
        assert!(call.sql.contains(" BEGIN x; SELECT @error"), "{}", call.sql);
        let ColumnData::String(Some(rows)) = &call.params[0] else { panic!("it is text") };
        assert_eq!(rows, "[[\"a\",0],[\"ç\",1],[null,2]]");
    }
}
