use std::fmt::Write as _;

use queria::function::Function;
use queria::transaction::BoxFuture;
use queria::{
    Backend, ConflictTarget, Dialect, Kind, LimitedWrites, Merge, NullOrder, NullsClash, Returned,
    Returning, Slices, Value, quote,
};

/// Oracle, over the network.
#[derive(Debug)]
pub struct Oracle;

impl Backend for Oracle {
    type Output<'a, T: Send + 'a> = BoxFuture<'a, T>;
    /// What `to_sql` shows, as it knows no server.
    const DIALECT: &'static dyn Dialect = &Form::Current;
}
impl Returning for Oracle {}
impl ConflictTarget for Oracle {}

/// How SQL is written, which depends on the version of the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Current,
    /// Before 12.1, which brought `FETCH FIRST` and `JSON_TABLE`.
    Before12,
}

impl Form {
    pub fn of([version, ..]: [u8; 5]) -> &'static Form {
        if version < 12 { &Form::Before12 } else { &Form::Current }
    }
}

/// How many values a [`list`] can have.
const LONGEST_LIST: usize = 32_767;

/// Before 12.1, a long list is a value of a collection type that every database has. Returns that
/// type, and how to get the value of an item. `None` for what none of them holds.
pub fn list(kind: Kind, values: &[Value]) -> Option<(&'static str, &'static str)> {
    let value = "COLUMN_VALUE";
    match kind {
        Kind::Bool | Kind::Int | Kind::Decimal | Kind::Float => Some(("ODCINUMBERLIST", value)),
        Kind::Text => Some(("ODCIVARCHAR2LIST", value)),
        Kind::Bytes | Kind::Uuid => Some(("ODCIRAWLIST", value)),
        Kind::Date => Some(("ODCIDATELIST", value)),
        Kind::DateTime | Kind::Timestamp if values.iter().all(has_whole_seconds) => {
            Some(("ODCIDATELIST", value))
        }
        // There is none for fractions of a second.
        Kind::DateTime | Kind::Timestamp => {
            Some(("ODCIVARCHAR2LIST", "TO_TIMESTAMP(COLUMN_VALUE, 'YYYY-MM-DD HH24:MI:SS.FF')"))
        }
        _ => None,
    }
}

/// The name in the database of a name in a struct. Oracle turns names without quotes into upper
/// case, so `books` is `BOOKS`. One with an upper-case letter is taken as it is, and so is what
/// stands in quotes.
pub fn folded(name: &str) -> String {
    match name.strip_prefix('"').and_then(|name| name.strip_suffix('"')) {
        Some(exact) => exact.to_owned(),
        None if name.chars().any(char::is_uppercase) => name.to_owned(),
        None => name.to_uppercase(),
    }
}

fn has_whole_seconds(value: &Value) -> bool {
    matches!(value, Value::DateTime(micros) | Value::Timestamp(micros) if micros % 1_000_000 == 0)
}

/// How a list in a JSON text is read: what to select from `v`, and the type of that. `None` for
/// what JSON has no form for.
fn in_json(kind: Kind) -> Option<(&'static str, &'static str)> {
    match kind {
        Kind::Bool | Kind::Int | Kind::Decimal | Kind::Float => Some(("v", "NUMBER")),
        Kind::Text => Some(("v", "VARCHAR2(4000)")),
        Kind::Bytes | Kind::Uuid => Some(("HEXTORAW(v)", "VARCHAR2(4000)")),
        Kind::Date => Some(("v", "DATE")),
        Kind::DateTime | Kind::Timestamp => Some(("v", "TIMESTAMP")),
        _ => None,
    }
}

/// The other way round: what to write in a struct for a name in the database.
pub fn unfolded(name: &str) -> String {
    let lower = name.to_lowercase();
    if folded(&lower) == name {
        lower
    } else if folded(name) == name {
        name.to_owned()
    } else {
        format!("\"{name}\"")
    }
}

/// A date and time in UTC, from a column or value of any type for dates.
macro_rules! local {
    ($argument:literal) => {
        concat!("CAST(", $argument, " AS TIMESTAMP)")
    };
}
macro_rules! utc {
    ($argument:literal) => {
        concat!("SYS_EXTRACT_UTC(CAST(", $argument, " AS TIMESTAMP WITH TIME ZONE))")
    };
}

/// The seconds between two dates and times, without the fraction that is left.
macro_rules! seconds {
    ($later:expr, $earlier:expr) => {
        concat!(
            "TRUNC(EXTRACT(DAY FROM ",
            $later,
            " - ",
            $earlier,
            ") * 86400 + \
             EXTRACT(HOUR FROM ",
            $later,
            " - ",
            $earlier,
            ") * 3600 + \
             EXTRACT(MINUTE FROM ",
            $later,
            " - ",
            $earlier,
            ") * 60 + \
             EXTRACT(SECOND FROM ",
            $later,
            " - ",
            $earlier,
            "))"
        )
    };
}

/// The day that is some months after another one, or the last of its month if that is shorter.
/// `ADD_MONTHS` alone would also move the last day of a month to the last one of a longer month.
macro_rules! month_later {
    ($date:expr) => {
        concat!(
            "LEAST(ADD_MONTHS(TRUNC(",
            $date,
            ", 'MM'), {1}) + EXTRACT(DAY FROM ",
            $date,
            ") - 1, \
             LAST_DAY(ADD_MONTHS(TRUNC(",
            $date,
            ", 'MM'), {1})))"
        )
    };
}

impl Dialect for Form {
    fn quote(&self) -> char {
        '"'
    }

    fn name(&self, sql: &mut String, name: &str) {
        quote(sql, '"', &folded(name));
    }

    /// Only Oracle 23 has them, and only in some places.
    fn has_booleans(&self) -> bool {
        false
    }

    fn no_table(&self) -> &'static str {
        " FROM DUAL"
    }

    fn slices(&self) -> Slices {
        match self {
            Form::Current => Slices::Fetch { needs_order: false },
            Form::Before12 => Slices::Rownum,
        }
    }

    /// Every value is sent with its type, also a NULL. Naming one here would change what a number
    /// is, and keep an index from being used.
    fn placeholder(&self, sql: &mut String, index: usize, _: Kind, _: bool) {
        let _ = write!(sql, ":{index}");
    }

    /// The same expression in `SELECT` and `GROUP BY` has to look the same.
    fn numbered(&self) -> bool {
        true
    }

    fn keeps_empty_text(&self) -> bool {
        false
    }

    /// The limit before Oracle 23.
    fn max_list(&self) -> usize {
        1000
    }

    /// The array is a JSON text, or a [`list`]. Many short lists take the server seconds to read, and
    /// there is one such statement for every length.
    fn lists_are_arrays(&self, length: usize, kind: Kind) -> bool {
        length > self.max_list() && in_json(kind).is_some()
    }

    fn split_array(&self, _: Kind, values: Vec<Value>) -> Vec<Vec<Value>> {
        match self {
            Form::Current => vec![values],
            Form::Before12 => values.chunks(LONGEST_LIST).map(<[_]>::to_vec).collect(),
        }
    }

    /// 11g would go through all of the arrays for each row if they had conditions of their own.
    fn in_arrays(&self, sql: &mut String, kind: Kind, arrays: &[(usize, &[Value])]) -> bool {
        if *self != Form::Before12 {
            return false;
        }
        let lists = arrays.iter().map(|(index, values)| {
            let (ty, value) = list(kind, values).expect("it is only asked for these");
            (index, ty, value)
        });
        let lists: Vec<_> = lists.collect();
        let mut values = arrays.iter().flat_map(|(_, values)| *values);
        let has_null = values.any(|value| matches!(value, Value::Null));
        let mixed = lists.iter().any(|(_, ty, _)| *ty != lists[0].1);
        for (i, (index, ty, value)) in lists.iter().enumerate() {
            sql.push_str(if i == 0 { " IN (" } else { " UNION ALL " });
            let value = match *ty {
                "ODCIDATELIST" if mixed => "CAST(COLUMN_VALUE AS TIMESTAMP)",
                _ => value,
            };
            let _ = write!(sql, "SELECT {value} FROM TABLE(:{index})");
            if !has_null {
                // Then it can join a table to what `NOT IN` leaves out.
                let _ = write!(sql, " WHERE {value} IS NOT NULL");
            }
        }
        sql.push(')');
        true
    }

    fn in_array(&self, sql: &mut String, index: usize, kind: Kind, values: &[Value]) {
        if self.in_arrays(sql, kind, &[(index, values)]) {
            return;
        }
        let (mut value, ty) = in_json(kind).expect("it is only asked for these");
        if ty == "TIMESTAMP" && values.iter().all(has_whole_seconds) {
            // A `DATE` can only use its index then, and a `TIMESTAMP` can too.
            value = "CAST(v AS DATE)";
        }
        let _ = write!(
            sql,
            " IN (SELECT {value} FROM JSON_TABLE(:{index}, '$[*]' ERROR ON ERROR \
             COLUMNS (v {ty} PATH '$')))"
        );
    }

    fn like_escape(&self) -> &'static str {
        " ESCAPE '\\'"
    }

    fn null_order(&self) -> NullOrder {
        NullOrder::Native
    }

    fn limited_writes(&self) -> LimitedWrites {
        LimitedWrites::ByCheckedSubquery
    }

    fn write_alias(&self) -> &'static str {
        " "
    }

    fn insert_alias(&self) -> &'static str {
        " "
    }

    fn locks_slices(&self) -> bool {
        false
    }

    /// The statement runs once for each row, all of them in one trip to the server.
    fn rows_per_insert(&self, _: usize, _: bool) -> usize {
        1
    }

    fn default_row(&self) -> &'static str {
        " ({0}) VALUES (DEFAULT)"
    }

    fn returning(&self) -> bool {
        true
    }

    fn returned(&self) -> Returned {
        Returned::Into
    }

    fn groups_queries(&self) -> bool {
        false
    }

    fn aggregates_queries(&self) -> bool {
        true
    }

    fn nulls_clash(&self) -> NullsClash {
        NullsClash::BesideValues
    }

    fn needs_conflict_target(&self) -> bool {
        true
    }

    fn merge(&self) -> Option<Merge> {
        Some(Merge { hint: "", end: "" })
    }

    fn function(&self, function: Function, kind: Kind) -> &'static str {
        use Function::*;
        // Only a `DATE` has no fraction, and Oracle treats it differently.
        let date = kind == Kind::Date;
        let zoned = kind == Kind::Timestamp;
        match function {
            Lower => "LOWER({0})",
            Upper => "UPPER({0})",
            Trim => "TRIM({0})",
            TrimStart => "LTRIM({0})",
            TrimEnd => "RTRIM({0})",
            CharCount => "LENGTH({0})",
            Contains => "INSTR({0}, {1}) > 0",
            StartsWith => "SUBSTR({0}, 1, LENGTH({1})) = {1}",
            EndsWith => "SUBSTR({0}, -LENGTH({1})) = {1}",
            Replace => "REPLACE({0}, {1}, {2})",
            Substring => "SUBSTR({0}, {1}, {2})",
            Concat => "{0} || {1}",
            // Oracle writes 0.5 as `.5`.
            ToText if kind == Kind::Int => "TO_CHAR({0})",
            ToText if kind == Kind::Float => {
                "REGEXP_REPLACE(TO_CHAR(CAST({0} AS NUMBER), 'TM9'), '^(-?)\\.', '\\10.')"
            }
            ToText => "REGEXP_REPLACE(TO_CHAR({0}, 'TM9'), '^(-?)\\.', '\\10.')",
            ToInteger => "TO_NUMBER({0})",
            ToFloat => "CAST({0} AS BINARY_DOUBLE)",
            Abs => "ABS({0})",
            // `BINARY_DOUBLE` can't be rounded to a number of places everywhere.
            Round if kind == Kind::Float => "ROUND(CAST({0} AS NUMBER), {1})",
            Round => "ROUND({0}, {1})",
            Floor => "FLOOR({0})",
            Ceil => "CEIL({0})",
            Divide => "CAST({0} AS BINARY_DOUBLE) / NULLIF({1}, 0)",
            Remainder => "MOD({0}, NULLIF({1}, 0))",
            Year => "EXTRACT(YEAR FROM {0})",
            Month => "EXTRACT(MONTH FROM {0})",
            Day => "EXTRACT(DAY FROM {0})",
            Hour if zoned => concat!("EXTRACT(HOUR FROM ", utc!("{0}"), ")"),
            Hour => concat!("EXTRACT(HOUR FROM ", local!("{0}"), ")"),
            Minute if zoned => concat!("EXTRACT(MINUTE FROM ", utc!("{0}"), ")"),
            Minute => concat!("EXTRACT(MINUTE FROM ", local!("{0}"), ")"),
            // It has a fraction.
            Second if zoned => concat!("FLOOR(EXTRACT(SECOND FROM ", utc!("{0}"), "))"),
            Second => concat!("FLOOR(EXTRACT(SECOND FROM ", local!("{0}"), "))"),
            StartOfDay if date => "{0}",
            StartOfDay if zoned => concat!("TRUNC(", utc!("{0}"), ")"),
            StartOfDay => "TRUNC({0})",
            StartOfMonth if zoned => concat!("TRUNC(", utc!("{0}"), ", 'MM')"),
            StartOfMonth => "TRUNC({0}, 'MM')",
            StartOfYear if zoned => concat!("TRUNC(", utc!("{0}"), ", 'YYYY')"),
            StartOfYear => "TRUNC({0}, 'YYYY')",
            AddSeconds if date => "TRUNC({0} + {1} / 86400)",
            AddSeconds => "{0} + NUMTODSINTERVAL({1}, 'SECOND')",
            AddDays if date => "{0} + {1}",
            // A number would turn a `TIMESTAMP` into a `DATE`, which has no fractions.
            AddDays => "{0} + NUMTODSINTERVAL({1}, 'DAY')",
            AddMonths if date => month_later!("{0}"),
            AddMonths if zoned => concat!(
                "{0} + NUMTODSINTERVAL(",
                month_later!(utc!("{0}")),
                " - TRUNC(",
                utc!("{0}"),
                "), 'DAY')"
            ),
            AddMonths => {
                concat!("{0} + NUMTODSINTERVAL(", month_later!("{0}"), " - TRUNC({0}), 'DAY')")
            }
            SecondsSince if date => "({0} - {1}) * 86400",
            SecondsSince if zoned => seconds!(utc!("{0}"), utc!("{1}")),
            SecondsSince => seconds!(local!("{0}"), local!("{1}")),
            // It converts the second to the type of the first, unlike `COALESCE`.
            Coalesce => "NVL({0}, {1})",
            // It takes two NULLs for the same.
            IsDistinctFrom => "DECODE({0}, {1}, 0, 1) = 1",
            IsTrue => "CASE WHEN {?0} THEN 1 ELSE 0 END",
            CountDistinct => "COUNT(DISTINCT {0})",
            CountWhere => "COUNT(CASE WHEN {?0} THEN 1 END)",
            Sum => "SUM({0})",
            Average => "AVG({0})",
            Min => "MIN({0})",
            Max => "MAX({0})",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for (name, real) in [
            ("books", "BOOKS"),
            ("v$x_1", "V$X_1"),
            ("Books", "Books"),
            ("BOOKS", "BOOKS"),
            ("\"books\"", "books"),
        ] {
            assert_eq!(folded(name), real);
            assert_eq!(folded(&unfolded(real)), real);
        }
        assert_eq!(unfolded("BOOKS"), "books");
        assert_eq!(unfolded("aB"), "aB");
        assert_eq!(unfolded("books"), "\"books\"");
        assert_eq!(unfolded("1"), "1");
    }
}
