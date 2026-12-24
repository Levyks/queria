//! Functions the database runs: the ones of every database, and what only Postgres has.

pub use queria::function::{DateFunctions, NumberFunctions, TextFunctions};

use std::sync::Arc;

use queria::private::{Node, Operand, Tree, operator, pattern, template};
use queria::{Bind, Comparable, Element, SqlType, Value};

use crate::{Cond, Expr, Postgres};

type Mapped<O, U> = Expr<<<O as Operand>::Type as SqlType>::Map<U>>;

/// Text regardless of upper and lower case, and regular expressions.
///
/// Comparisons in Postgres tell upper from lower case, unlike in MySQL.
pub trait PostgresText: Operand<Backend = Postgres>
where
    Self::Type: SqlType<Base = String>,
{
    /// Whether the text contains another, ignoring case. `%` and `_` have no special
    /// meaning.
    fn contains_ignore_case<R: Comparable<String, Postgres>>(&self, text: R) -> Cond {
        let text = text.into_side();
        match pattern(&text, "%", "%") {
            Some(pattern) => operator(self.to_tree(), " ILIKE ", pattern),
            None => template("STRPOS(LOWER({0}), LOWER({1})) > 0", vec![self.to_tree(), text]),
        }
    }

    /// Whether the text starts with another, ignoring case.
    fn starts_with_ignore_case<R: Comparable<String, Postgres>>(&self, text: R) -> Cond {
        let text = text.into_side();
        match pattern(&text, "", "%") {
            Some(pattern) => operator(self.to_tree(), " ILIKE ", pattern),
            None => template("STARTS_WITH(LOWER({0}), LOWER({1}))", vec![self.to_tree(), text]),
        }
    }

    /// Whether both texts are the same, ignoring case. An index on `LOWER(column)` helps.
    fn eq_ignore_case<R: Comparable<String, Postgres>>(&self, text: R) -> Cond {
        template("LOWER({0}) = LOWER({1})", vec![self.to_tree(), text.into_side()])
    }

    /// Whether a regular expression of Postgres matches some part of the text. Start it
    /// with `(?i)` to ignore case.
    fn matches<R: Comparable<String, Postgres>>(&self, expression: R) -> Cond {
        operator(self.to_tree(), " ~ ", expression.into_side())
    }
}
impl<O: Operand<Backend = Postgres>> PostgresText for O where O::Type: SqlType<Base = String> {}

fn array<T: Element>(items: Vec<Value>) -> Tree {
    Arc::new(Node::Param(Value::Array(items), Vec::<T>::KIND))
}

/// Columns that hold an array, such as `text[]`.
pub trait ArrayFunctions<T: Element>: Operand<Backend = Postgres>
where
    Self::Type: SqlType<Base = Vec<T>>,
{
    /// Whether an item of the array has this value.
    fn has<R: Comparable<T, Postgres>>(&self, item: R) -> Cond {
        let item = item.into_side();
        match &*item {
            // Like this, it can use an index on the array.
            Node::Param(value, _) => {
                operator(self.to_tree(), " @> ", array::<T>(vec![value.clone()]))
            }
            _ => template("{1} = ANY({0})", vec![self.to_tree(), item]),
        }
    }

    /// Whether the array has every one of these: `m.tags.has_all(["a", "b"])`.
    fn has_all<I>(&self, items: I) -> Cond
    where
        I: IntoIterator,
        I::Item: Bind<T>,
    {
        operator(self.to_tree(), " @> ", array::<T>(items.into_iter().map(Bind::bind).collect()))
    }

    /// Whether the array has at least one of these.
    fn has_any<I>(&self, items: I) -> Cond
    where
        I: IntoIterator,
        I::Item: Bind<T>,
    {
        operator(self.to_tree(), " && ", array::<T>(items.into_iter().map(Bind::bind).collect()))
    }

    /// The number of items.
    fn item_count(&self) -> Mapped<Self, i64> {
        template("CARDINALITY({0})::bigint", vec![self.to_tree()])
    }
}
impl<T: Element, O: Operand<Backend = Postgres>> ArrayFunctions<T> for O where
    O::Type: SqlType<Base = Vec<T>>
{
}

/// The types of columns that hold JSON.
#[cfg(feature = "json")]
#[diagnostic::on_unimplemented(message = "`{Self}` is not JSON")]
pub trait JsonType: SqlType {}
#[cfg(feature = "json")]
impl JsonType for serde_json::Value {}
#[cfg(feature = "json")]
impl<T> JsonType for queria::Json<T> where queria::Json<T>: SqlType {}

/// Columns of `jsonb`.
#[cfg(feature = "json")]
pub trait JsonFunctions: Operand<Backend = Postgres>
where
    <Self::Type as SqlType>::Base: JsonType,
{
    /// A member of an object, NULL if it has none with this name.
    fn get<R: Comparable<String, Postgres>>(&self, key: R) -> Expr<Option<serde_json::Value>> {
        template("{0} -> {1}", vec![self.to_tree(), key.into_side()])
    }

    /// A member of an object as text. JSON's `null` becomes NULL.
    fn get_text<R: Comparable<String, Postgres>>(&self, key: R) -> Expr<Option<String>> {
        template("{0} ->> {1}", vec![self.to_tree(), key.into_side()])
    }

    /// Whether it contains this JSON at the top: every member of an object, or every item
    /// of an array. It can use a GIN index.
    fn contains_json(&self, json: serde_json::Value) -> Cond {
        let json = Comparable::<serde_json::Value, Postgres>::into_side(json);
        operator(self.to_tree(), " @> ", json)
    }

    /// Whether an object has a member with this name, even if it is `null`.
    fn has_key<R: Comparable<String, Postgres>>(&self, key: R) -> Cond {
        operator(self.to_tree(), " ? ", key.into_side())
    }
}
#[cfg(feature = "json")]
impl<O: Operand<Backend = Postgres>> JsonFunctions for O where <O::Type as SqlType>::Base: JsonType {}
