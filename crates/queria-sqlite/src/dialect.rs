use queria::function::Function;
use queria::{
    Backend, Conflict, ConflictTarget, Dialect, Kind, LimitedWrites, NullOrder, Result, Returning,
    quote,
};

/// SQLite, inside this process.
#[derive(Debug)]
pub struct Sqlite;

impl Backend for Sqlite {
    type Output<'a, T: Send + 'a> = Result<T>;
    const DIALECT: &'static dyn Dialect = &Sqlite;
}
impl Returning for Sqlite {}
impl ConflictTarget for Sqlite {}

impl Dialect for Sqlite {
    fn quote(&self) -> char {
        '"'
    }

    fn placeholder(&self, sql: &mut String, _: usize, _: Kind, _: bool) {
        sql.push('?');
    }

    fn max_params(&self) -> usize {
        32_766
    }

    fn searches_with_like(&self) -> bool {
        false
    }

    fn null_order(&self) -> NullOrder {
        NullOrder::Native
    }

    fn unlimited(&self) -> &'static str {
        " LIMIT -1"
    }

    fn limited_writes(&self) -> LimitedWrites {
        LimitedWrites::BySubquery
    }

    fn locks_rows(&self) -> bool {
        false
    }

    /// One prepared insert run for each row beats longer ones inside one process.
    fn rows_per_insert(&self, _: usize, _: bool) -> usize {
        1
    }

    /// SQLite looks at a limit to plan the query. It would do so again for each new value, and
    /// the statement cache forgets the values between uses.
    fn limits_are_params(&self) -> bool {
        false
    }

    fn returning(&self) -> bool {
        true
    }

    fn returning_knows_alias(&self) -> bool {
        false
    }

    fn needs_conflict_target(&self) -> bool {
        true
    }

    fn conflict(&self, sql: &mut String, conflict: &Conflict<'_>) {
        if conflict.any {
            sql.push_str("ON CONFLICT DO NOTHING");
            return;
        }
        let list = |sql: &mut String, columns: &[&str], each: &dyn Fn(&mut String, &str)| {
            for (i, column) in columns.iter().enumerate() {
                sql.push_str(if i > 0 { ", " } else { "" });
                each(sql, column);
            }
        };
        sql.push_str("ON CONFLICT (");
        list(sql, conflict.key, &|sql, column| quote(sql, '"', column));
        if conflict.update.is_empty() {
            sql.push_str(") DO NOTHING");
            return;
        }
        sql.push_str(") DO UPDATE SET ");
        list(sql, conflict.update, &|sql, column| {
            quote(sql, '"', column);
            sql.push_str(" = excluded.");
            quote(sql, '"', column);
        });
    }

    /// Dates are text such as `2026-03-05 10:30:15.25`, so their parts are at fixed places.
    /// SQLite's own functions for dates round away what is smaller than a millisecond, so
    /// they only get the whole seconds, and the fraction is put back.
    fn function(&self, function: Function, kind: Kind) -> &'static str {
        use Function::*;
        let date = kind == Kind::Date;
        match function {
            Lower => "LOWER({0})",
            Upper => "UPPER({0})",
            Trim => "TRIM({0})",
            TrimStart => "LTRIM({0})",
            TrimEnd => "RTRIM({0})",
            CharCount => "LENGTH({0})",
            Contains => "INSTR({0}, {1}) > 0",
            // A range can use an index. The last character of all ends it.
            StartsWith => "{0} >= {1} AND {0} < {1} || CHAR(1114111)",
            EndsWith => "SUBSTR({0}, LENGTH({0}) - LENGTH({1}) + 1) = {1}",
            Replace => "REPLACE({0}, {1}, {2})",
            Substring => "SUBSTR({0}, {1}, {2})",
            Concat => "{0} || {1}",
            ToText => "CAST({0} AS TEXT)",
            ToInteger => "CAST({0} AS INTEGER)",
            ToFloat => "CAST({0} AS REAL)",
            Abs => "ABS({0})",
            Round => "ROUND({0}, {1})",
            // SQLite is often built without FLOOR, CEIL and MOD. Larger numbers have no
            // fraction, and don't fit an integer.
            Floor => {
                "IIF(ABS({0}) < 9007199254740992, CAST({0} AS INTEGER) - \
                 ({0} < CAST({0} AS INTEGER)), {0})"
            }
            Ceil => {
                "IIF(ABS({0}) < 9007199254740992, CAST({0} AS INTEGER) + \
                 ({0} > CAST({0} AS INTEGER)), {0})"
            }
            // Dividing by zero is NULL.
            Divide => "CAST({0} AS REAL) / {1}",
            Remainder if kind == Kind::Int => "{0} % {1}",
            Remainder => "{0} - {1} * CAST({0} / {1} AS INTEGER)",
            Year => "CAST(SUBSTR({0}, 1, 4) AS INTEGER)",
            Month => "CAST(SUBSTR({0}, 6, 2) AS INTEGER)",
            Day => "CAST(SUBSTR({0}, 9, 2) AS INTEGER)",
            Hour => "CAST(SUBSTR({0}, 12, 2) AS INTEGER)",
            Minute => "CAST(SUBSTR({0}, 15, 2) AS INTEGER)",
            Second => "CAST(SUBSTR({0}, 18, 2) AS INTEGER)",
            StartOfDay if date => "{0}",
            StartOfDay => "SUBSTR({0}, 1, 10) || ' 00:00:00'",
            StartOfMonth if date => "SUBSTR({0}, 1, 7) || '-01'",
            StartOfMonth => "SUBSTR({0}, 1, 7) || '-01 00:00:00'",
            StartOfYear if date => "SUBSTR({0}, 1, 4) || '-01-01'",
            StartOfYear => "SUBSTR({0}, 1, 4) || '-01-01 00:00:00'",
            AddSeconds if date => "DATE({0}, {1} || ' seconds')",
            AddSeconds => "DATETIME(SUBSTR({0}, 1, 19), {1} || ' seconds') || SUBSTR({0}, 20)",
            AddDays if date => "DATE({0}, {1} || ' days')",
            AddDays => "DATETIME(SUBSTR({0}, 1, 19), {1} || ' days') || SUBSTR({0}, 20)",
            // `floor` keeps the last day of a shorter month.
            AddMonths if date => "DATE({0}, {1} || ' months', 'floor')",
            AddMonths => {
                "DATETIME(SUBSTR({0}, 1, 19), {1} || ' months', 'floor') || SUBSTR({0}, 20)"
            }
            SecondsSince => {
                "CAST(UNIXEPOCH(SUBSTR({0}, 1, 19)) - UNIXEPOCH(SUBSTR({1}, 1, 19)) + \
                 (CAST('0' || SUBSTR({0}, 20) AS REAL) - CAST('0' || SUBSTR({1}, 20) AS REAL)) \
                 AS INTEGER)"
            }
            Coalesce => "COALESCE({0}, {1})",
            IsDistinctFrom => "{0} IS DISTINCT FROM {1}",
            IsTrue => "{0} IS TRUE",
            CountDistinct => "COUNT(DISTINCT {0})",
            CountWhere => "COUNT(*) FILTER (WHERE {0})",
            Sum => "SUM({0})",
            Average => "AVG({0})",
            Min => "MIN({0})",
            Max => "MAX({0})",
        }
    }
}
