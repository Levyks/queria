//! What generated code uses. Not covered by any compatibility promise.

pub use crate::error::Result;
pub use crate::expr::{
    Assign, Col, Cond, Expr, Given, IntoCond, IntoExpr, Operand, SetBorrowed, SetValue,
};
pub use crate::function::pattern;
pub use crate::group::SumOf;
pub use crate::link::Many;
pub use crate::node::{Cell, Link, Node, Source, Tree};
pub use crate::query::Query;
pub use crate::raw::{FromRow, RawRow};
pub use crate::select::{Cells, Decode, Select, With, mapped};
pub use crate::table::{Cols, ColumnInfo, Row, Table, TableInfo};
pub use crate::value::{Element, Kind, Mismatch, Number, SqlType, Value};
pub use crate::write::{Insert, Upsert};

/// What `==` and the other operators mean for ordinary values inside `#[queries]`.
/// Columns have inherent methods with these names, which win.
pub trait Plain {
    fn q_eq<R: ?Sized>(&self, other: &R) -> bool
    where
        Self: PartialEq<R>,
    {
        self == other
    }
    fn q_ne<R: ?Sized>(&self, other: &R) -> bool
    where
        Self: PartialEq<R>,
    {
        self != other
    }
    fn q_lt<R: ?Sized>(&self, other: &R) -> bool
    where
        Self: PartialOrd<R>,
    {
        self < other
    }
    fn q_le<R: ?Sized>(&self, other: &R) -> bool
    where
        Self: PartialOrd<R>,
    {
        self <= other
    }
    fn q_gt<R: ?Sized>(&self, other: &R) -> bool
    where
        Self: PartialOrd<R>,
    {
        self > other
    }
    fn q_ge<R: ?Sized>(&self, other: &R) -> bool
    where
        Self: PartialOrd<R>,
    {
        self >= other
    }
}
impl<T: ?Sized> Plain for T {}

/// `&&` and `||` with a plain `bool` on the left. The right side may be a condition.
pub trait PlainBool {
    fn q_and<R: FromBool>(self, other: impl FnOnce() -> R) -> R;
    fn q_or<R: FromBool>(self, other: impl FnOnce() -> R) -> R;
}
impl PlainBool for bool {
    fn q_and<R: FromBool>(self, other: impl FnOnce() -> R) -> R {
        if self { other() } else { R::from_bool(false) }
    }
    fn q_or<R: FromBool>(self, other: impl FnOnce() -> R) -> R {
        if self { R::from_bool(true) } else { other() }
    }
}
impl PlainBool for &bool {
    fn q_and<R: FromBool>(self, other: impl FnOnce() -> R) -> R {
        (*self).q_and(other)
    }
    fn q_or<R: FromBool>(self, other: impl FnOnce() -> R) -> R {
        (*self).q_or(other)
    }
}

pub trait FromBool {
    fn from_bool(value: bool) -> Self;
}
impl FromBool for bool {
    fn from_bool(value: bool) -> Self {
        value
    }
}
impl<B> FromBool for Cond<B> {
    fn from_bool(value: bool) -> Self {
        Expr::of(Node::Bool(value))
    }
}

/// A column's name, for `upsert!(... keep column)`.
pub fn column_name<T, B>(column: Col<T, B>) -> &'static str {
    column.name
}

/// Where a column comes from.
pub fn source<T, B>(column: &Col<T, B>) -> Source {
    column.source
}

/// The name in the database of a field.
pub const fn field_name(table: &'static TableInfo, field: &str) -> &'static str {
    let mut i = 0;
    while i < table.columns.len() {
        if same(table.columns[i].field, field) {
            return table.columns[i].name;
        }
        i += 1;
    }
    panic!("the table has no such column")
}

/// The key column that `#[belongs_to]` refers to.
pub const fn single_key(table: &'static TableInfo) -> &'static str {
    let mut found = None;
    let mut i = 0;
    while i < table.columns.len() {
        if table.columns[i].key {
            assert!(
                found.is_none(),
                "`belongs_to` needs a table with one key column; add `key = other_column`"
            );
            found = Some(table.columns[i].name);
        }
        i += 1;
    }
    match found {
        Some(name) => name,
        None => panic!("`belongs_to` needs a table with a `#[key]`"),
    }
}

/// Whether two expressions are equal, for the functions of an adapter.
pub fn equal<B>(a: Tree, b: Tree) -> Cond<B> {
    Expr::of(Node::Compare(" = ", a, b))
}

/// Builds the expression `sql_fn!` describes.
pub fn template<T: SqlType, B>(text: &'static str, args: Vec<Tree>) -> Expr<T, B> {
    Expr::of(Node::Template(text, args, T::KIND == Kind::Bool))
}

/// Builds a condition or a value from an operator that one database has.
pub fn operator<T, B>(a: Tree, operator: &'static str, b: Tree) -> Expr<T, B> {
    Expr::of(Node::Compare(operator, a, b))
}

/// The name of the first column an insert must set and doesn't, or `None`.
pub const fn missing(table: &TableInfo, fields: &[&str]) -> Option<&'static str> {
    let mut i = 0;
    while i < table.columns.len() {
        let c = &table.columns[i];
        if !(c.generated || c.default || c.nullable || contains(fields, c.field)) {
            return Some(c.field);
        }
        i += 1;
    }
    None
}

/// The name of the first column an insert sets and may not, or `None`.
pub const fn forbidden(table: &TableInfo, fields: &[&str]) -> Option<&'static str> {
    let mut i = 0;
    while i < table.columns.len() {
        let c = &table.columns[i];
        if c.generated && contains(fields, c.field) {
            return Some(c.field);
        }
        i += 1;
    }
    None
}

const fn contains(list: &[&str], item: &str) -> bool {
    let mut i = 0;
    while i < list.len() {
        if same(list[i], item) {
            return true;
        }
        i += 1;
    }
    false
}

const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Fails to compile when an insert doesn't fit its table.
pub const fn check_insert(table: &TableInfo, fields: &[&str]) {
    if let Some(column) = missing(table, fields) {
        const_panic("missing required column `", column);
    }
    if let Some(column) = forbidden(table, fields) {
        const_panic("the database generates column `", column);
    }
}

const fn const_panic(message: &str, column: &str) {
    // Constant panics can print one string, so the pieces are joined by hand.
    let mut text = [0u8; 128];
    let mut length = 0;
    let parts = [message.as_bytes(), column.as_bytes(), b"`"];
    let mut p = 0;
    while p < parts.len() {
        let mut i = 0;
        while i < parts[p].len() && length < text.len() {
            text[length] = parts[p][i];
            length += 1;
            i += 1;
        }
        p += 1;
    }
    let (text, _) = text.split_at(length);
    match std::str::from_utf8(text) {
        Ok(text) => panic!("{}", text),
        Err(_) => panic!("a required column is missing"),
    }
}
