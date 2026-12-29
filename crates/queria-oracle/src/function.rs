//! Functions the database runs: the ones of every database, and what only Oracle has.

pub use queria::function::{DateFunctions, NumberFunctions, TextFunctions};

use queria::function::Function;
use queria::private::{Node, Operand, Tree, equal, pattern, template};
use queria::{Comparable, Kind, SqlType};

use crate::dialect::Form;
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
        like(self, text.into_side(), "%", "INSTR(UPPER({0}), UPPER({1})) > 0")
    }

    /// Whether the text starts with another, ignoring case.
    fn starts_with_ignore_case<R: Comparable<String, Oracle>>(&self, text: R) -> Cond {
        like(self, text.into_side(), "", "SUBSTR(UPPER({0}), 1, LENGTH({1})) = UPPER({1})")
    }

    /// Whether both texts are the same, ignoring case. An index on `UPPER(column)` helps.
    fn eq_ignore_case<R: Comparable<String, Oracle>>(&self, text: R) -> Cond {
        let upper = |text| Tree::new(Node::Function(Function::Upper, Kind::Text, vec![text]));
        equal(upper(self.to_tree()), upper(text.into_side()))
    }

    /// Whether a regular expression of Oracle matches some part of the text.
    fn matches<R: Comparable<String, Oracle>>(&self, expression: R) -> Cond {
        template("REGEXP_LIKE({0}, {1})", vec![self.to_tree(), expression.into_side()])
    }
}

/// Looks for a known text with `LIKE`, where every text has an empty one in it, and for another
/// with a function.
fn like<O: Operand<Backend = Oracle>>(
    operand: &O,
    text: Tree,
    before: &str,
    function: &'static str,
) -> Cond {
    match pattern(&Form::Current, &text, before, "%") {
        Some(pattern) => {
            let args = vec![operand.to_tree(), pattern];
            template("UPPER({0}) LIKE UPPER({1}) ESCAPE '\\'", args)
        }
        None => template(function, vec![operand.to_tree(), text]),
    }
}

impl<O: Operand<Backend = Oracle>> OracleText for O where O::Type: SqlType<Base = String> {}
