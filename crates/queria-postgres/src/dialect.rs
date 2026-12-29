use std::fmt::Write as _;

use queria::function::Function;
use queria::transaction::BoxFuture;
use queria::{
    Backend, Conflict, ConflictTarget, Dialect, Kind, LimitedWrites, NullOrder, Returning, quote,
};

/// Postgres, over the network.
#[derive(Debug)]
pub struct Postgres;

impl Backend for Postgres {
    type Output<'a, T: Send + 'a> = BoxFuture<'a, T>;
    const DIALECT: &'static dyn Dialect = &Postgres;
}
impl Returning for Postgres {}
impl ConflictTarget for Postgres {}

/// Writes the name of a type, for a cast.
fn type_name(sql: &mut String, kind: Kind) {
    let name = match kind {
        Kind::Bool => "boolean",
        Kind::Int => "bigint",
        Kind::Float => "double precision",
        Kind::Decimal => "numeric",
        Kind::Text => "text",
        Kind::Bytes => "bytea",
        Kind::Uuid => "uuid",
        Kind::Date => "date",
        Kind::Time => "time",
        Kind::DateTime => "timestamp",
        Kind::Timestamp => "timestamptz",
        Kind::Json => "jsonb",
        Kind::Array(of) => {
            type_name(sql, *of);
            "[]"
        }
        Kind::Named(name) => {
            for (i, part) in name.split('.').enumerate() {
                sql.push_str(if i > 0 { "." } else { "" });
                quote(sql, '"', part);
            }
            ""
        }
    };
    sql.push_str(name);
}

impl Dialect for Postgres {
    fn quote(&self) -> char {
        '"'
    }

    fn placeholder(&self, sql: &mut String, index: usize, kind: Kind, typed: bool) {
        let _ = write!(sql, "${index}");
        // Without it, Postgres takes the type from the other side, such as a column of
        // `integer`, whose index would be of no use for a `bigint`.
        if typed {
            sql.push_str("::");
            type_name(sql, kind);
        }
    }

    fn numbered(&self) -> bool {
        true
    }

    fn lists_are_arrays(&self, _: usize, _: Kind) -> bool {
        true
    }

    fn null_order(&self) -> NullOrder {
        NullOrder::Native
    }

    fn limited_writes(&self) -> LimitedWrites {
        LimitedWrites::ByKey
    }

    fn locks_outer_joins(&self) -> bool {
        false
    }

    fn rows_per_insert(&self, left: usize, overwrites: bool) -> usize {
        // One statement can't overwrite a row twice, so a list with a key twice needs
        // one statement for each row.
        if overwrites {
            return 1;
        }
        // Powers of two, so that lists of every length share few statements.
        1 << left.min(1024).ilog2()
    }

    fn returning(&self) -> bool {
        true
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
            sql.push_str(" = EXCLUDED.");
            quote(sql, '"', column);
        });
    }

    fn function(&self, function: Function, kind: Kind) -> &'static str {
        use Function::*;
        let date = kind == Kind::Date;
        match function {
            Lower => "LOWER({0})",
            Upper => "UPPER({0})",
            Trim => "BTRIM({0})",
            TrimStart => "LTRIM({0})",
            TrimEnd => "RTRIM({0})",
            CharCount => "CHAR_LENGTH({0})::bigint",
            Contains => "STRPOS({0}, {1}) > 0",
            StartsWith => "STARTS_WITH({0}, {1})",
            EndsWith => "RIGHT({0}, CHAR_LENGTH({1})) = {1}",
            Replace => "REPLACE({0}, {1}, {2})",
            Substring => {
                "SUBSTRING({0}, LEAST({1}, 2147483647)::integer, LEAST({2}, 2147483647)::integer)"
            }
            // Not CONCAT, which takes NULL for an empty text.
            Concat => "{0} || {1}",
            ToText => "{0}::text",
            ToInteger => "{0}::bigint",
            ToFloat => "{0}::double precision",
            Abs => "ABS({0})",
            // Only `numeric` can be rounded to a number of places.
            Round if kind == Kind::Decimal => "ROUND({0}, {1}::integer)",
            Round => "ROUND({0}::numeric, {1}::integer)::double precision",
            Floor => "FLOOR({0})",
            Ceil => "CEIL({0})",
            Divide => "{0}::double precision / NULLIF({1}, 0)",
            Remainder if kind == Kind::Float => {
                "MOD({0}::numeric, NULLIF({1}, 0)::numeric)::double precision"
            }
            Remainder => "MOD({0}, NULLIF({1}, 0))",
            Year => "EXTRACT(YEAR FROM {0})::bigint",
            Month => "EXTRACT(MONTH FROM {0})::bigint",
            Day => "EXTRACT(DAY FROM {0})::bigint",
            Hour => "EXTRACT(HOUR FROM {0}::timestamp)::bigint",
            Minute => "EXTRACT(MINUTE FROM {0}::timestamp)::bigint",
            // It has a fraction, and a cast would round it.
            Second => "FLOOR(EXTRACT(SECOND FROM {0}::timestamp))::bigint",
            StartOfDay if date => "{0}",
            StartOfDay => "DATE_TRUNC('day', {0})",
            StartOfMonth if date => "DATE_TRUNC('month', {0}::timestamp)::date",
            StartOfMonth => "DATE_TRUNC('month', {0})",
            StartOfYear if date => "DATE_TRUNC('year', {0}::timestamp)::date",
            StartOfYear => "DATE_TRUNC('year', {0})",
            AddSeconds if date => "({0} + MAKE_INTERVAL(secs => {1}))::date",
            AddSeconds => "{0} + MAKE_INTERVAL(secs => {1})",
            AddDays if date => "{0} + {1}::integer",
            AddDays => "{0} + MAKE_INTERVAL(days => {1}::integer)",
            AddMonths if date => "({0} + MAKE_INTERVAL(months => {1}::integer))::date",
            AddMonths => "{0} + MAKE_INTERVAL(months => {1}::integer)",
            SecondsSince if date => "({0} - {1}) * 86400::bigint",
            SecondsSince => "TRUNC(EXTRACT(EPOCH FROM {0} - {1}))::bigint",
            // A column of `integer` may be filled with, or compared with, a larger number.
            Coalesce if matches!(kind, Kind::Int | Kind::Float) => "COALESCE({0}, {1})",
            Coalesce => "COALESCE({0}, {=1})",
            IsDistinctFrom if kind == Kind::Int => "{0} IS DISTINCT FROM {1}",
            IsDistinctFrom => "{0} IS DISTINCT FROM {=1}",
            IsTrue => "{0} IS TRUE",
            CountDistinct => "COUNT(DISTINCT {0})",
            CountWhere => "COUNT(*) FILTER (WHERE {0})",
            // The sum of `bigint` is `numeric`.
            Sum if kind == Kind::Int => "SUM({0})::bigint",
            Sum if kind == Kind::Float => "SUM({0})::double precision",
            Sum => "SUM({0})",
            Average => "AVG({0})::double precision",
            Min => "MIN({0})",
            Max => "MAX({0})",
        }
    }
}
