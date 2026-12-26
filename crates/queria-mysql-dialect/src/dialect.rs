use queria::function::Function;
use queria::{Conflict, Dialect, Kind, LimitedWrites, NullOrder, quote};

/// The SQL that MySQL 8 understands.
#[derive(Debug)]
pub struct MySql {
    /// How many rows one `INSERT` writes at most.
    pub rows_per_insert: usize,
}

impl Dialect for MySql {
    fn quote(&self) -> char {
        '`'
    }

    fn placeholder(&self, sql: &mut String, _: usize, _: Kind, _: bool) {
        sql.push('?');
    }

    fn default_row(&self) -> &'static str {
        " () VALUES ()"
    }

    fn null_order(&self) -> NullOrder {
        NullOrder::Emulated
    }

    fn unlimited(&self) -> &'static str {
        " LIMIT 9223372036854775807"
    }

    fn rows_per_insert(&self, left: usize, _: bool) -> usize {
        left.min(self.rows_per_insert)
    }

    fn limited_writes(&self) -> LimitedWrites {
        LimitedWrites::Native
    }

    fn conflict(&self, sql: &mut String, conflict: &Conflict<'_>) {
        sql.push_str("ON DUPLICATE KEY UPDATE ");
        if conflict.update.is_empty() {
            // Setting a key to itself keeps the row. `INSERT IGNORE` would hide other
            // errors too.
            let column = conflict.key.first().copied().unwrap_or_default();
            quote(sql, '`', column);
            sql.push_str(" = ");
            quote(sql, '`', column);
        }
        for (i, column) in conflict.update.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            quote(sql, '`', column);
            sql.push_str(" = VALUES(");
            quote(sql, '`', column);
            sql.push(')');
        }
    }

    fn function(&self, function: Function, _: Kind) -> &'static str {
        match function {
            Function::Lower => "LOWER({0})",
            Function::Upper => "UPPER({0})",
            Function::Trim => "TRIM({0})",
            Function::TrimStart => "LTRIM({0})",
            Function::TrimEnd => "RTRIM({0})",
            Function::CharCount => "CHAR_LENGTH({0})",
            Function::Contains => "LOCATE({1}, {0}) > 0",
            Function::StartsWith => "LEFT({0}, CHAR_LENGTH({1})) = {1}",
            Function::EndsWith => "RIGHT({0}, CHAR_LENGTH({1})) = {1}",
            Function::Replace => "REPLACE({0}, {1}, {2})",
            Function::Substring => "SUBSTRING({0}, {1}, {2})",
            Function::Concat => "CONCAT({0}, {1})",
            Function::ToText => "CAST({0} AS CHAR)",
            Function::ToInteger => "CAST({0} AS SIGNED)",
            Function::ToFloat => "CAST({0} AS DOUBLE)",
            Function::Abs => "ABS({0})",
            Function::Round => "ROUND({0}, {1})",
            Function::Floor => "FLOOR({0})",
            Function::Ceil => "CEILING({0})",
            Function::Divide => "CAST({0} AS DOUBLE) / NULLIF({1}, 0)",
            Function::Remainder => "MOD({0}, NULLIF({1}, 0))",
            Function::Year => "YEAR({0})",
            Function::Month => "MONTH({0})",
            Function::Day => "DAYOFMONTH({0})",
            Function::Hour => "HOUR({0})",
            Function::Minute => "MINUTE({0})",
            Function::Second => "SECOND({0})",
            Function::StartOfDay => "CAST(DATE({0}) AS DATETIME)",
            Function::StartOfMonth => "CAST(DATE_FORMAT({0}, '%Y-%m-01') AS DATETIME)",
            Function::StartOfYear => "CAST(DATE_FORMAT({0}, '%Y-01-01') AS DATETIME)",
            Function::AddSeconds => "DATE_ADD({0}, INTERVAL {1} SECOND)",
            Function::AddDays => "DATE_ADD({0}, INTERVAL {1} DAY)",
            Function::AddMonths => "DATE_ADD({0}, INTERVAL {1} MONTH)",
            Function::SecondsSince => "TIMESTAMPDIFF(SECOND, {1}, {0})",
            Function::Coalesce => "COALESCE({0}, {1})",
            Function::IsDistinctFrom => "NOT ({0} <=> {1})",
            Function::IsTrue => "COALESCE({0}, FALSE)",
            Function::CountDistinct => "COUNT(DISTINCT {0})",
            Function::CountWhere => "COUNT(CASE WHEN {0} THEN 1 END)",
            Function::Sum => "SUM({0})",
            Function::Average => "AVG({0})",
            Function::Min => "MIN({0})",
            Function::Max => "MAX({0})",
        }
    }
}
