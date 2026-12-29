//! Functions the database runs: the ones of every database, and what only SQLite has.

pub use queria::function::{DateFunctions, NumberFunctions, TextFunctions};

use queria::private::{Operand, pattern, template};
use queria::{Comparable, SqlType};

#[cfg(feature = "json")]
use crate::Expr;
use crate::{Cond, Sqlite};

/// Text regardless of upper and lower case, patterns, and searching in documents.
///
/// SQLite only knows the upper and lower case of the letters A to Z.
pub trait SqliteText: Operand<Backend = Sqlite>
where
    Self::Type: SqlType<Base = String>,
{
    /// Whether the text contains another, ignoring case. `%` and `_` have no special
    /// meaning.
    fn contains_ignore_case<R: Comparable<String, Sqlite>>(&self, text: R) -> Cond {
        let text = text.into_side();
        match pattern(&Sqlite, &text, "%", "%") {
            Some(pattern) => template("{0} LIKE {1} ESCAPE '\\'", vec![self.to_tree(), pattern]),
            None => template("INSTR(LOWER({0}), LOWER({1})) > 0", vec![self.to_tree(), text]),
        }
    }

    /// Whether the text starts with another, ignoring case.
    fn starts_with_ignore_case<R: Comparable<String, Sqlite>>(&self, text: R) -> Cond {
        let text = text.into_side();
        match pattern(&Sqlite, &text, "", "%") {
            Some(pattern) => template("{0} LIKE {1} ESCAPE '\\'", vec![self.to_tree(), pattern]),
            None => template("INSTR(LOWER({0}), LOWER({1})) = 1", vec![self.to_tree(), text]),
        }
    }

    /// Whether both texts are the same, ignoring case. An index with `COLLATE NOCASE` helps.
    fn eq_ignore_case<R: Comparable<String, Sqlite>>(&self, text: R) -> Cond {
        template("{0} = {1} COLLATE NOCASE", vec![self.to_tree(), text.into_side()])
    }

    /// Whether the whole text has this form, where `*` is any text, `?` any character, and
    /// `[a-f]` one of a few.
    fn glob<R: Comparable<String, Sqlite>>(&self, pattern: R) -> Cond {
        template("{0} GLOB {1}", vec![self.to_tree(), pattern.into_side()])
    }

    /// Searches a column of a virtual table made with FTS5, in its own language:
    /// `docs().filter(|d| d.body.full_text("rust AND \"query builder\""))`.
    fn full_text<R: Comparable<String, Sqlite>>(&self, query: R) -> Cond {
        template("{0} MATCH {1}", vec![self.to_tree(), query.into_side()])
    }
}
impl<O: Operand<Backend = Sqlite>> SqliteText for O where O::Type: SqlType<Base = String> {}

/// Columns of JSON. A name is always a name: one with a dot or a `$` in it isn't a path.
#[cfg(feature = "json")]
pub trait JsonFunctions: Operand<Backend = Sqlite>
where
    <Self::Type as SqlType>::Base: queria::JsonType,
{
    /// A member of an object, NULL if it has none with this name.
    fn get<R: Comparable<String, Sqlite>>(&self, key: R) -> Expr<Option<serde_json::Value>> {
        template("{0} -> ('$.' || JSON_QUOTE({1}))", vec![self.to_tree(), key.into_side()])
    }

    /// A member of an object as text. JSON's `null` becomes NULL.
    fn get_text<R: Comparable<String, Sqlite>>(&self, key: R) -> Expr<Option<String>> {
        // `->>` makes numbers of these two.
        let text = "CASE JSON_TYPE({0}, '$.' || JSON_QUOTE({1})) WHEN 'true' THEN 'true' \
                    WHEN 'false' THEN 'false' \
                    ELSE CAST({0} ->> ('$.' || JSON_QUOTE({1})) AS TEXT) END";
        template(text, vec![self.to_tree(), key.into_side()])
    }

    /// Whether an object has a member with this name, even if it is `null`.
    fn has_key<R: Comparable<String, Sqlite>>(&self, key: R) -> Cond {
        template(
            "JSON_TYPE({0}, '$.' || JSON_QUOTE({1})) IS NOT NULL",
            vec![self.to_tree(), key.into_side()],
        )
    }
}
#[cfg(feature = "json")]
impl<O: Operand<Backend = Sqlite>> JsonFunctions for O where
    <O::Type as SqlType>::Base: queria::JsonType
{
}
