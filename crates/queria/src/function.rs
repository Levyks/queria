//! Functions the database runs. The methods are in traits that work on columns and
//! expressions; an adapter adds its own the same way.

use std::sync::Arc;

use crate::expr::{Comparable, Cond, Expr, IntoExpr, Operand};
use crate::node::{Node, Tree};
use crate::render::{Backend as _, Dialect, LIKE};
use crate::value::{Kind, Number, SqlType, Temporal, Value};

/// The functions every database has under some name. Each adapter supplies the SQL, which
/// may depend on the type of the first argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Function {
    Lower,
    Upper,
    Trim,
    TrimStart,
    TrimEnd,
    CharCount,
    Contains,
    StartsWith,
    EndsWith,
    Replace,
    /// Text, first character counting from 1, number of characters.
    Substring,
    Concat,
    ToText,
    ToInteger,
    ToFloat,
    Abs,
    Round,
    Floor,
    Ceil,
    /// Division with a fraction. NULL when dividing by zero.
    Divide,
    /// NULL when dividing by zero.
    Remainder,
    Year,
    Month,
    Day,
    Hour,
    Minute,
    Second,
    StartOfDay,
    StartOfMonth,
    StartOfYear,
    AddSeconds,
    AddDays,
    AddMonths,
    /// Whole seconds from `{1}` to `{0}`.
    SecondsSince,
    Coalesce,
    IsDistinctFrom,
    /// True or false, never NULL.
    IsTrue,
    CountDistinct,
    /// Rows for which a condition is true.
    CountWhere,
    Sum,
    Average,
    Min,
    Max,
}

impl Function {
    /// Whether it makes one value of many rows.
    pub(crate) fn is_aggregate(self) -> bool {
        use Function::*;
        matches!(self, CountDistinct | CountWhere | Sum | Average | Min | Max)
    }

    /// The type of its result, when the first argument has this one.
    pub(crate) fn returns(self, kind: Kind) -> Kind {
        use Function::*;
        match self {
            Lower | Upper | Trim | TrimStart | TrimEnd | Replace | Substring | ToText => Kind::Text,
            Contains | StartsWith | EndsWith | IsDistinctFrom | IsTrue => Kind::Bool,
            CharCount | ToInteger | Year | Month | Day | Hour | Minute | Second | SecondsSince
            | CountDistinct | CountWhere => Kind::Int,
            ToFloat | Divide | Average => Kind::Float,
            Concat | Abs | Round | Floor | Ceil | Remainder | StartOfDay | StartOfMonth
            | StartOfYear | AddSeconds | AddDays | AddMonths | Coalesce | Sum | Min | Max => kind,
        }
    }
}

type Mapped<O, U> = Expr<<<O as Operand>::Type as SqlType>::Map<U>, <O as Operand>::Backend>;
type Same<O> = Expr<<O as Operand>::Type, <O as Operand>::Backend>;

fn call<O: Operand, T, B>(function: Function, operand: &O) -> Expr<T, B> {
    Expr::call(function, O::Type::KIND, vec![operand.to_tree()])
}

fn call2<O: Operand, T, B>(function: Function, operand: &O, other: Tree) -> Expr<T, B> {
    Expr::call(function, O::Type::KIND, vec![operand.to_tree(), other])
}

/// Rounding leaves whole numbers as they are, and some databases would turn them into
/// another type.
fn rounded<O: Operand>(function: Function, operand: &O, places: Option<Tree>) -> Same<O> {
    if O::Type::KIND == Kind::Int {
        return Expr::new(operand.to_tree());
    }
    let args = std::iter::once(operand.to_tree()).chain(places).collect();
    Expr::call(function, O::Type::KIND, args)
}

/// A pattern for `LIKE`, when the text is known now. That lets the database use an index
/// for a prefix.
#[doc(hidden)]
pub fn pattern(dialect: &dyn Dialect, text: &Tree, before: &str, after: &str) -> Option<Tree> {
    let Node::Param(Value::Text(text), _) = &**text else {
        return None;
    };
    let mut pattern = String::with_capacity(text.len() + 2);
    pattern.push_str(before);
    text.chars().for_each(|c| dialect.escape_like(&mut pattern, c));
    pattern.push_str(after);
    Some(Arc::new(Node::Param(Value::Text(pattern), Kind::Text)))
}

fn search<O: Operand>(
    operand: &O,
    text: Tree,
    function: Function,
    before: &str,
    after: &str,
) -> Cond<O::Backend> {
    let dialect = O::Backend::DIALECT;
    let like = dialect.searches_with_like()
        && (function != Function::EndsWith || dialect.like_minds_spaces());
    match pattern(dialect, &text, before, after).filter(|_| like) {
        Some(pattern) => Expr::of(Node::Compare(LIKE, operand.to_tree(), pattern)),
        None => call2(function, operand, text),
    }
}

/// Functions on text.
pub trait TextFunctions: Operand
where
    Self::Type: SqlType<Base = String>,
{
    fn to_lowercase(&self) -> Same<Self> {
        call(Function::Lower, self)
    }

    fn to_uppercase(&self) -> Same<Self> {
        call(Function::Upper, self)
    }

    fn trim(&self) -> Same<Self> {
        call(Function::Trim, self)
    }

    fn trim_start(&self) -> Same<Self> {
        call(Function::TrimStart, self)
    }

    fn trim_end(&self) -> Same<Self> {
        call(Function::TrimEnd, self)
    }

    /// The number of characters. Not called `len`, which counts bytes in Rust.
    fn char_count(&self) -> Mapped<Self, i64> {
        call(Function::CharCount, self)
    }

    /// Whether the text contains another. `%` and `_` have no special meaning.
    fn contains<R: Comparable<String, Self::Backend>>(&self, text: R) -> Cond<Self::Backend> {
        search(self, text.into_side(), Function::Contains, "%", "%")
    }

    fn starts_with<R: Comparable<String, Self::Backend>>(&self, text: R) -> Cond<Self::Backend> {
        search(self, text.into_side(), Function::StartsWith, "", "%")
    }

    fn ends_with<R: Comparable<String, Self::Backend>>(&self, text: R) -> Cond<Self::Backend> {
        search(self, text.into_side(), Function::EndsWith, "%", "")
    }

    fn replace<F, T>(&self, from: F, to: T) -> Same<Self>
    where
        F: Comparable<String, Self::Backend>,
        T: Comparable<String, Self::Backend>,
    {
        let args = vec![self.to_tree(), from.into_side(), to.into_side()];
        Expr::call(Function::Replace, Kind::Text, args)
    }

    /// `count` characters after skipping `start` of them.
    fn substring(&self, start: u32, count: u32) -> Same<Self> {
        let number = |n: u32| Arc::new(Node::Param(Value::Int(n.into()), Kind::Int));
        // In 64 bits, so the last `start` doesn't overflow.
        let first = Arc::new(Node::Param(Value::Int(i64::from(start) + 1), Kind::Int));
        let args = vec![self.to_tree(), first, number(count)];
        Expr::call(Function::Substring, Kind::Text, args)
    }

    /// This text followed by another.
    fn concat<R: IntoExpr<Self::Type, Self::Backend>>(&self, other: R) -> Same<Self> {
        call2(Function::Concat, self, other.into_tree())
    }

    /// Reads the text as a whole number.
    fn to_integer(&self) -> Mapped<Self, i64> {
        call(Function::ToInteger, self)
    }
}
impl<O: Operand> TextFunctions for O where O::Type: SqlType<Base = String> {}

/// Functions on numbers, besides `+`, `-` and `*`.
pub trait NumberFunctions: Operand
where
    Self::Type: Number,
{
    fn abs(&self) -> Same<Self> {
        call(Function::Abs, self)
    }

    /// Rounded to a number of decimal places.
    fn round(&self, places: u8) -> Same<Self> {
        let places = Arc::new(Node::Param(Value::Int(places.into()), Kind::Int));
        rounded(Function::Round, self, Some(places))
    }

    fn floor(&self) -> Same<Self> {
        rounded(Function::Floor, self, None)
    }

    fn ceil(&self) -> Same<Self> {
        rounded(Function::Ceil, self, None)
    }

    /// Division that keeps the fraction, and is NULL when dividing by zero. There is no
    /// `/`, because databases disagree about what it means for whole numbers.
    fn divide<R>(&self, by: R) -> Expr<Option<f64>, Self::Backend>
    where
        R: Comparable<<Self::Type as SqlType>::Base, Self::Backend>,
    {
        call2(Function::Divide, self, by.into_side())
    }

    /// The rest of a division, NULL when dividing by zero.
    fn remainder<R>(&self, by: R) -> Expr<<Self::Type as SqlType>::Null, Self::Backend>
    where
        R: Comparable<<Self::Type as SqlType>::Base, Self::Backend>,
    {
        call2(Function::Remainder, self, by.into_side())
    }

    fn to_text(&self) -> Mapped<Self, String> {
        call(Function::ToText, self)
    }

    fn to_float(&self) -> Mapped<Self, f64> {
        call(Function::ToFloat, self)
    }
}
impl<O: Operand> NumberFunctions for O where O::Type: Number {}

/// Functions on dates and times.
pub trait DateFunctions: Operand
where
    Self::Type: Temporal,
{
    fn year(&self) -> Mapped<Self, i64> {
        call(Function::Year, self)
    }

    fn month(&self) -> Mapped<Self, i64> {
        call(Function::Month, self)
    }

    /// The day of the month.
    fn day(&self) -> Mapped<Self, i64> {
        call(Function::Day, self)
    }

    fn hour(&self) -> Mapped<Self, i64> {
        call(Function::Hour, self)
    }

    fn minute(&self) -> Mapped<Self, i64> {
        call(Function::Minute, self)
    }

    fn second(&self) -> Mapped<Self, i64> {
        call(Function::Second, self)
    }

    fn start_of_day(&self) -> Same<Self> {
        call(Function::StartOfDay, self)
    }

    fn start_of_month(&self) -> Same<Self> {
        call(Function::StartOfMonth, self)
    }

    fn start_of_year(&self) -> Same<Self> {
        call(Function::StartOfYear, self)
    }

    fn add_seconds<R: Comparable<i64, Self::Backend>>(&self, seconds: R) -> Same<Self> {
        call2(Function::AddSeconds, self, seconds.into_side())
    }

    fn add_days<R: Comparable<i64, Self::Backend>>(&self, days: R) -> Same<Self> {
        call2(Function::AddDays, self, days.into_side())
    }

    /// A day the target month doesn't have becomes its last one.
    fn add_months<R: Comparable<i64, Self::Backend>>(&self, months: R) -> Same<Self> {
        call2(Function::AddMonths, self, months.into_side())
    }

    /// Whole seconds from another moment to this one.
    fn seconds_since<R>(&self, earlier: R) -> Mapped<Self, i64>
    where
        R: IntoExpr<Self::Type, Self::Backend>,
    {
        call2(Function::SecondsSince, self, earlier.into_tree())
    }
}
impl<O: Operand> DateFunctions for O where O::Type: Temporal {}
