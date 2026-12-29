//! Functions the database runs: the ones of every database, and what only SQL Server has.

pub use queria::function::{DateFunctions, NumberFunctions, TextFunctions};

use queria::private::{Operand, template};
use queria::{Comparable, SqlType};

use crate::{Cond, SqlServer};

/// Text to the letter.
///
/// Comparisons in SQL Server follow the collation of a column. The usual ones ignore upper and
/// lower case, and all of them ignore spaces at the end.
pub trait SqlServerText: Operand<Backend = SqlServer>
where
    Self::Type: SqlType<Base = String>,
{
    /// Whether both texts are the same to the letter case and to the spaces at the end, as a
    /// token or a password hash should be. It can use an index.
    fn eq_exact<R: Comparable<String, SqlServer>>(&self, text: R) -> Cond {
        template(
            "{0} = {1} AND CAST({0} AS NVARCHAR(MAX)) + N'.' = \
             CAST({1} AS NVARCHAR(MAX)) + N'.' COLLATE Latin1_General_100_BIN2",
            vec![self.to_tree(), text.into_side()],
        )
    }

    /// Whether the text contains another with the same upper and lower case.
    fn contains_exact<R: Comparable<String, SqlServer>>(&self, text: R) -> Cond {
        template(
            "{0} LIKE '%' + REPLACE(REPLACE(REPLACE({1}, '[', '[[]'), '%', '[%]'), '_', '[_]') \
             + '%' COLLATE Latin1_General_100_BIN2",
            vec![self.to_tree(), text.into_side()],
        )
    }
}
impl<O: Operand<Backend = SqlServer>> SqlServerText for O where O::Type: SqlType<Base = String> {}

/// The members with a name. `OPENJSON` refuses a document that is only a number or a word, but
/// not as an item of an array. An array itself has numbers for names.
#[cfg(feature = "json")]
macro_rules! members {
    () => {
        " FROM OPENJSON('[' + CAST({0} AS NVARCHAR(MAX)) + ']') d \
         CROSS APPLY OPENJSON(CASE WHEN d.[type] = 5 THEN d.[value] END) m \
         WHERE m.[key] = {1})"
    };
}

/// Columns that hold JSON.
#[cfg(feature = "json")]
pub trait JsonFunctions: Operand<Backend = SqlServer>
where
    <Self::Type as SqlType>::Base: queria::JsonType,
{
    /// A member of an object, NULL if it has none with this name.
    fn get<R: Comparable<String, SqlServer>>(
        &self,
        key: R,
    ) -> crate::Expr<Option<serde_json::Value>> {
        template(
            concat!(
                "(SELECT TOP (1) CASE m.[type] WHEN 0 THEN 'null' \
                 WHEN 1 THEN '\"' + STRING_ESCAPE(m.[value], 'json') + '\"' ELSE m.[value] END",
                members!()
            ),
            vec![self.to_tree(), key.into_side()],
        )
    }

    /// A member of an object as text. JSON's `null` becomes NULL.
    fn get_text<R: Comparable<String, SqlServer>>(&self, key: R) -> crate::Expr<Option<String>> {
        template(
            concat!("(SELECT TOP (1) m.[value]", members!()),
            vec![self.to_tree(), key.into_side()],
        )
    }

    /// Whether an object has a member with this name, even if it is `null`.
    fn has_key<R: Comparable<String, SqlServer>>(&self, key: R) -> Cond {
        template(concat!("EXISTS (SELECT 1", members!()), vec![self.to_tree(), key.into_side()])
    }
}
#[cfg(feature = "json")]
impl<O: Operand<Backend = SqlServer>> JsonFunctions for O where
    <O::Type as SqlType>::Base: queria::JsonType
{
}
