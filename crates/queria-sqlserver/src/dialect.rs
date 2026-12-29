use std::fmt::Write as _;

use queria::function::Function;
use queria::transaction::BoxFuture;
use queria::{
    Backend, ConflictTarget, Dialect, Kind, LimitedWrites, Merge, NullOrder, NullsClash, Returned,
    Returning, Slices, Value,
};

use crate::convert::{Places, in_json, widest};

/// SQL Server 2019 or later, over the network.
#[derive(Debug)]
pub struct SqlServer;

impl Backend for SqlServer {
    type Output<'a, T: Send + 'a> = BoxFuture<'a, T>;
    const DIALECT: &'static dyn Dialect = &SqlServer;
}
impl Returning for SqlServer {}
impl ConflictTarget for SqlServer {}

/// Lists up to this length have a parameter for each value, as then the server knows how many
/// there are and finds a better plan. In longer ones that matters less than one statement for
/// every length, and a statement can't have more than 2100 parameters.
const PARAMETERS: usize = 64;

/// What stands around an insert whose row is left out if it exists. Only the error tells of any
/// unique key, and it is right whatever others insert meanwhile. One from a trigger is about
/// other rows, and stays an error.
pub const UNLESS_IT_EXISTS: [&str; 2] = [
    "BEGIN TRY ",
    " END TRY BEGIN CATCH IF ERROR_NUMBER() NOT IN (2601, 2627) \
     OR ERROR_PROCEDURE() IS NOT NULL OR XACT_STATE() = -1 THROW; END CATCH",
];

/// What follows an upsert, which is about one row. Without a unique key on its columns, or with
/// NULL in one that a filtered index leaves out, it would overwrite every row it finds.
pub const ONLY_ONE_ROW: &str = "; IF @@ROWCOUNT > 1 THROW 50000, \
    'the upsert found several rows; it needs columns with a unique key, which counts NULL too', 1;";

/// The same as [`Dialect::escape_like`] for a text that only the server knows. Without `N` the
/// pattern keeps the type of the text, so that an index of a `VARCHAR` column can be used.
macro_rules! literally {
    ($text:literal) => {
        concat!("REPLACE(REPLACE(REPLACE(", $text, ", '[', '[[]'), '%', '[%]'), '_', '[_]')")
    };
}

impl Dialect for SqlServer {
    fn quote(&self) -> char {
        '"'
    }

    fn name(&self, sql: &mut String, name: &str) {
        sql.push('[');
        for c in name.chars() {
            sql.push(c);
            sql.push_str(if c == ']' { "]" } else { "" });
        }
        sql.push(']');
    }

    fn has_booleans(&self) -> bool {
        false
    }

    fn slices(&self) -> Slices {
        Slices::Fetch { needs_order: true }
    }

    /// Its type is declared beside the SQL.
    fn placeholder(&self, sql: &mut String, index: usize, _: Kind, _: bool) {
        let _ = write!(sql, "@P{index}");
    }

    fn numbered(&self) -> bool {
        true
    }

    /// The server takes 2100, and two of them are the SQL and the declarations.
    fn max_params(&self) -> usize {
        2098
    }

    /// Not in `VARCHAR`.
    fn like_minds_spaces(&self) -> bool {
        false
    }

    /// A list in brackets needs no `ESCAPE`.
    fn escape_like(&self, pattern: &mut String, c: char) {
        if matches!(c, '%' | '_' | '[') {
            pattern.extend(['[', c, ']']);
        } else {
            pattern.push(c);
        }
    }

    fn lists_are_arrays(&self, length: usize, _: Kind) -> bool {
        length > PARAMETERS
    }

    /// No type has room for both many places and large numbers.
    fn split_array(&self, kind: Kind, mut values: Vec<Value>) -> Vec<Vec<Value>> {
        if kind != Kind::Decimal {
            return vec![values];
        }
        values.sort_by_key(|value| Places::of(value).after);
        let (mut arrays, mut places) = (vec![Vec::new()], Places::default());
        for value in values {
            let more = places.and(Places::of(&value));
            if more.fit() {
                places = more;
            } else {
                arrays.push(Vec::new());
                places = Places::of(&value);
            }
            arrays.last_mut().expect("it has one").push(value);
        }
        arrays
    }

    fn in_array(&self, sql: &mut String, index: usize, kind: Kind, values: &[Value]) {
        let ty = widest(kind, values.iter());
        let _ = write!(sql, " IN (SELECT v FROM OPENJSON(@P{index}) WITH (v {ty} '$'))");
    }

    fn rows_are_arrays(&self) -> bool {
        true
    }

    fn rows_share_types(&self) -> bool {
        true
    }

    fn groups_queries(&self) -> bool {
        false
    }

    fn nulls_clash(&self) -> NullsClash {
        NullsClash::Always
    }

    fn array_rows(&self, sql: &mut String, index: usize, kinds: &[Kind]) {
        sql.push_str("SELECT ");
        for i in 0..kinds.len() {
            let _ = write!(sql, "{}c{i}", if i > 0 { ", " } else { "" });
        }
        let _ = write!(sql, " FROM OPENJSON(@P{index}) WITH (");
        for (i, kind) in kinds.iter().enumerate() {
            let comma = if i > 0 { ", " } else { "" };
            let _ = write!(sql, "{comma}c{i} {} '$[{i}]'", in_json(*kind));
        }
        sql.push(')');
    }

    /// NULL sorts first, and nothing in the language changes that.
    fn null_order(&self) -> NullOrder {
        NullOrder::Emulated
    }

    fn limited_writes(&self) -> LimitedWrites {
        LimitedWrites::InQuery
    }

    fn writes_from(&self) -> bool {
        true
    }

    /// Nobody else can change the rows, or read them for an update of their own.
    fn lock_hint(&self) -> Option<&'static str> {
        Some(" WITH (UPDLOCK, ROWLOCK)")
    }

    /// With more than 5000 rows in one statement, the server would lock the whole table.
    fn rows_per_insert(&self, left: usize, overwrites: bool) -> usize {
        if overwrites { 1 } else { left.min(1000) }
    }

    fn returned(&self) -> Returned {
        Returned::Output
    }

    fn returning(&self) -> bool {
        true
    }

    fn needs_conflict_target(&self) -> bool {
        true
    }

    fn leaves_out(&self) -> Option<[&'static str; 2]> {
        Some(UNLESS_IT_EXISTS)
    }

    fn count_rows(&self) -> &'static str {
        "COUNT_BIG(*)"
    }

    /// Without the hint, two at the same time can both find no row and both insert one.
    fn merge(&self) -> Option<Merge> {
        Some(Merge { hint: " WITH (HOLDLOCK)", end: ONLY_ONE_ROW })
    }

    fn function(&self, function: Function, kind: Kind) -> &'static str {
        use Function::*;
        let (date, moment) = (kind == Kind::Date, kind == Kind::Timestamp);
        match function {
            Lower => "LOWER({0})",
            Upper => "UPPER({0})",
            Trim => "TRIM({0})",
            TrimStart => "LTRIM({0})",
            TrimEnd => "RTRIM({0})",
            // LEN leaves out spaces at the end. The collation makes it count characters, and not
            // the two halves of some.
            CharCount => {
                "LEN((CAST({0} AS NVARCHAR(MAX)) + N'.') COLLATE Latin1_General_100_CI_AS_SC) - 1"
            }
            Contains => concat!("{0} LIKE '%' + ", literally!("{1}"), " + '%'"),
            StartsWith => concat!("{0} LIKE ", literally!("{1}"), " + '%'"),
            // In VARCHAR, LIKE ignores spaces at the end of the text.
            EndsWith => concat!("CAST({0} AS NVARCHAR(MAX)) LIKE '%' + ", literally!("{1}")),
            // These cut off what is longer than 8000 bytes, unless the type has no limit.
            Replace => "REPLACE(CAST({0} AS NVARCHAR(MAX)), {1}, {2})",
            Concat => "CAST({0} AS NVARCHAR(MAX)) + {1}",
            Substring => {
                "SUBSTRING({0}, IIF({1} > 2147483647, 2147483647, {1}), \
                 IIF({2} > 2147483647, 2147483647, {2}))"
            }
            // A cast would only keep six digits.
            ToText if kind == Kind::Float => "FORMAT({0}, 'R', 'en-US')",
            ToText => "CAST({0} AS NVARCHAR(50))",
            ToInteger => "CAST({0} AS BIGINT)",
            ToFloat => "CAST({0} AS FLOAT)",
            Abs => "ABS({0})",
            // 99.9 becomes 100, which has a digit more than its type may have. Adding this nothing
            // makes room for it, and takes no places from the longest numbers.
            Round if kind == Kind::Decimal => "ROUND({0} + CAST(0 AS DECIMAL(1, 1)), {1})",
            Round => "ROUND({0}, {1})",
            Floor => "FLOOR({0})",
            Ceil => "CEILING({0})",
            Divide => "CAST({0} AS FLOAT) / NULLIF({1}, 0)",
            Remainder if kind == Kind::Float => "{0} - {1} * ROUND({0} / NULLIF({1}, 0), 0, 1)",
            Remainder => "{0} % NULLIF({1}, 0)",
            // The parts of a moment are those it has in UTC, whatever offset it was written with.
            Year if moment => "YEAR(SWITCHOFFSET({0}, 0))",
            Year => "YEAR({0})",
            Month if moment => "MONTH(SWITCHOFFSET({0}, 0))",
            Month => "MONTH({0})",
            Day if moment => "DAY(SWITCHOFFSET({0}, 0))",
            Day => "DAY({0})",
            Hour if moment => "DATEPART(HOUR, SWITCHOFFSET({0}, 0))",
            Hour => "DATEPART(HOUR, CAST({0} AS DATETIME2))",
            Minute if moment => "DATEPART(MINUTE, SWITCHOFFSET({0}, 0))",
            Minute => "DATEPART(MINUTE, CAST({0} AS DATETIME2))",
            Second => "DATEPART(SECOND, CAST({0} AS DATETIME2))",
            StartOfDay if date => "{0}",
            StartOfDay if moment => "CAST(CAST(SWITCHOFFSET({0}, 0) AS DATE) AS DATETIMEOFFSET)",
            StartOfDay => "CAST(CAST({0} AS DATE) AS DATETIME2)",
            StartOfMonth if date => "DATEFROMPARTS(YEAR({0}), MONTH({0}), 1)",
            StartOfMonth if moment => {
                "CAST(DATEFROMPARTS(YEAR(SWITCHOFFSET({0}, 0)), \
                 MONTH(SWITCHOFFSET({0}, 0)), 1) AS DATETIMEOFFSET)"
            }
            StartOfMonth => "CAST(DATEFROMPARTS(YEAR({0}), MONTH({0}), 1) AS DATETIME2)",
            StartOfYear if date => "DATEFROMPARTS(YEAR({0}), 1, 1)",
            StartOfYear if moment => {
                "CAST(DATEFROMPARTS(YEAR(SWITCHOFFSET({0}, 0)), 1, 1) AS DATETIMEOFFSET)"
            }
            StartOfYear => "CAST(DATEFROMPARTS(YEAR({0}), 1, 1) AS DATETIME2)",
            // DATEADD takes an INT, which has room for 68 years of seconds.
            AddSeconds if date => {
                "CAST(DATEADD(SECOND, {1} % 86400, DATEADD(DAY, {1} / 86400, \
                 CAST({0} AS DATETIME2))) AS DATE)"
            }
            AddSeconds => "DATEADD(SECOND, {1} % 86400, DATEADD(DAY, {1} / 86400, {0}))",
            AddDays => "DATEADD(DAY, {1}, {0})",
            AddMonths if moment => "DATEADD(MONTH, {1}, SWITCHOFFSET({0}, 0))",
            AddMonths => "DATEADD(MONTH, {1}, {0})",
            // DATEDIFF counts how often the clock turns to a new second.
            SecondsSince => "DATEDIFF_BIG(MICROSECOND, {1}, {0}) / 1000000",
            Coalesce => "COALESCE({0}, {1})",
            // True or false, also with NULL. An index can be used when this is negated.
            IsDistinctFrom => {
                "NOT ({0} = {1} AND {0} IS NOT NULL AND {1} IS NOT NULL \
                 OR {0} IS NULL AND {1} IS NULL)"
            }
            IsTrue => "CASE WHEN {?0} THEN 1 ELSE 0 END",
            CountDistinct => "COUNT_BIG(DISTINCT {0})",
            CountWhere => "COUNT_BIG(CASE WHEN {?0} THEN 1 END)",
            // The sum of INT is INT, and its average has no fraction.
            Sum if kind == Kind::Int => "SUM(CAST({0} AS BIGINT))",
            Sum => "SUM({0})",
            Average => "AVG(CAST({0} AS FLOAT))",
            Min if kind == Kind::Bool => "MIN(CAST({0} AS TINYINT))",
            Min => "MIN({0})",
            Max if kind == Kind::Bool => "MAX(CAST({0} AS TINYINT))",
            Max => "MAX({0})",
        }
    }
}
