//! Functions the database runs: the ones of every database, and what only Oracle has.

pub use queria::function::{DateFunctions, NumberFunctions, TextFunctions};

use queria::private::{Operand, template};
use queria::{Comparable, SqlType};

use crate::{Cond, Oracle};

/// Text regardless of upper and lower case, and regular expressions.
///
/// Comparisons in Oracle tell upper from lower case.
pub trait OracleText: Operand<Backend = Oracle>
where
    Self::Type: SqlType<Base = String>,
{
    /// Whether the text contains another, ignoring case.
    fn contains_ignore_case<R: Comparable<String, Oracle>>(&self, text: R) -> Cond {
        let args = vec![self.to_tree(), text.into_side()];
        template("INSTR(UPPER({0}), UPPER({1})) > 0", args)
    }

    /// Whether the text starts with another, ignoring case.
    fn starts_with_ignore_case<R: Comparable<String, Oracle>>(&self, text: R) -> Cond {
        let args = vec![self.to_tree(), text.into_side()];
        template("SUBSTR(UPPER({0}), 1, LENGTH({1})) = UPPER({1})", args)
    }

    /// Whether both texts are the same, ignoring case. An index on `UPPER(column)` helps.
    fn eq_ignore_case<R: Comparable<String, Oracle>>(&self, text: R) -> Cond {
        template("UPPER({0}) = UPPER({1})", vec![self.to_tree(), text.into_side()])
    }

    /// Whether a regular expression of Oracle matches some part of the text.
    fn matches<R: Comparable<String, Oracle>>(&self, expression: R) -> Cond {
        template("REGEXP_LIKE({0}, {1})", vec![self.to_tree(), expression.into_side()])
    }
}
impl<O: Operand<Backend = Oracle>> OracleText for O where O::Type: SqlType<Base = String> {}
