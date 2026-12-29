//! From expressions in a `select` to Rust values in a result.

use std::marker::PhantomData;

use crate::error::{Error, Result};
use crate::expr::{Col, Expr, Operand};
use crate::function::Function;
use crate::node::{Node, Tree};
use crate::render::Backend;
use crate::value::{Kind, SqlType, Value};

/// The values of one row, in the order they were selected.
pub struct Cells<'a> {
    values: &'a mut dyn Iterator<Item = Value>,
    pub(crate) convert: Convert,
}

/// Turns a value into the one that a type of this kind is read from. The last argument is whether
/// it is an `Option`.
pub type Convert = fn(Value, Kind, bool) -> Value;

impl<'a> Cells<'a> {
    pub fn new(values: &'a mut dyn Iterator<Item = Value>) -> Self {
        Cells { values, convert: |value, _, _| value }
    }

    /// For a database without some of the types, such as dates in SQLite, which arrive as
    /// text. `convert` leaves alone what it can't read, and that is an error then.
    pub fn converting(values: &'a mut dyn Iterator<Item = Value>, convert: Convert) -> Self {
        Cells { values, convert }
    }

    #[doc(hidden)]
    pub fn raw(&mut self) -> Value {
        self.values.next().unwrap_or(Value::Null)
    }

    /// Reads the next value. `name` is only used in an error.
    #[doc(hidden)]
    pub fn read<T: SqlType>(&mut self, name: &str) -> Result<T> {
        T::from_value((self.convert)(self.raw(), T::KIND, T::NULLABLE))
            .map_err(|e| Error::Decode { column: name.to_owned(), message: e.0 })
    }
}

/// Builds one result from a row.
pub trait Decode: Send + Sync + 'static {
    type Out;
    fn decode(&self, cells: &mut Cells<'_>) -> Result<Self::Out>;
}

/// What `select` accepts: columns, expressions, whole tables, tuples and `row!`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be selected",
    note = "select a column, an expression, a tuple of them, or a struct inside `#[queries]`"
)]
pub trait Select<B> {
    type Out: Send + 'static;
    type Decoder: Decode<Out = Self::Out>;
    #[doc(hidden)]
    fn columns(self, columns: &mut Vec<Tree>) -> Self::Decoder;
}

#[doc(hidden)]
pub struct One<T>(&'static str, PhantomData<fn() -> T>);

impl<T: SqlType> Decode for One<T> {
    type Out = T;
    fn decode(&self, cells: &mut Cells<'_>) -> Result<T> {
        cells.read(self.0)
    }
}

impl<T: SqlType, B: Backend> Select<B> for Col<T, B> {
    type Out = T;
    type Decoder = One<T>;
    fn columns(self, columns: &mut Vec<Tree>) -> One<T> {
        columns.push(self.to_tree());
        One(self.name, PhantomData)
    }
}

impl<T: SqlType, B: Backend> Select<B> for Expr<T, B> {
    type Out = T;
    type Decoder = One<T>;
    fn columns(self, columns: &mut Vec<Tree>) -> One<T> {
        // A comparison with NULL is NULL. A filter treats that as false, and so does this, unless
        // `nullable` asks to know.
        let condition = !T::NULLABLE
            && match &*self.tree {
                Node::Compare(..)
                | Node::All(_)
                | Node::Any(_)
                | Node::Not(_)
                | Node::InList(..)
                | Node::InQuery(..)
                | Node::Function(
                    Function::Contains | Function::StartsWith | Function::EndsWith,
                    ..,
                ) => true,
                Node::Template(..) => T::KIND == Kind::Bool,
                _ => false,
            };
        columns.push(if condition {
            Tree::new(Node::Function(Function::IsTrue, Kind::Bool, vec![self.tree]))
        } else {
            self.tree
        });
        One("(computed)", PhantomData)
    }
}

/// Decodes with a function. Used by `#[table]`.
#[doc(hidden)]
pub struct With<T>(pub fn(&mut Cells<'_>) -> Result<T>);

impl<T: 'static> Decode for With<T> {
    type Out = T;
    fn decode(&self, cells: &mut Cells<'_>) -> Result<T> {
        (self.0)(cells)
    }
}

/// Several selections and the function that builds a struct from them.
#[doc(hidden)]
pub struct Mapped<S, F>(S, F);

#[doc(hidden)]
pub fn mapped<S, F>(selection: S, build: F) -> Mapped<S, F> {
    Mapped(selection, build)
}

impl<B, S, F, T> Select<B> for Mapped<S, F>
where
    S: Select<B>,
    F: Fn(S::Out) -> T + Send + Sync + 'static,
    T: Send + 'static,
{
    type Out = T;
    type Decoder = Mapped<S::Decoder, F>;
    fn columns(self, columns: &mut Vec<Tree>) -> Self::Decoder {
        Mapped(self.0.columns(columns), self.1)
    }
}

impl<D, F, T> Decode for Mapped<D, F>
where
    D: Decode,
    F: Fn(D::Out) -> T + Send + Sync + 'static,
{
    type Out = T;
    fn decode(&self, cells: &mut Cells<'_>) -> Result<T> {
        self.0.decode(cells).map(&self.1)
    }
}

impl<B> Select<B> for () {
    type Out = ();
    type Decoder = ();
    fn columns(self, _: &mut Vec<Tree>) {}
}

impl Decode for () {
    type Out = ();
    fn decode(&self, _: &mut Cells<'_>) -> Result<()> {
        Ok(())
    }
}

macro_rules! tuples {
    ($($name:ident $index:tt),*) => {
        impl<B_, $($name: Select<B_>),*> Select<B_> for ($($name,)*) {
            type Out = ($($name::Out,)*);
            type Decoder = ($($name::Decoder,)*);
            fn columns(self, columns: &mut Vec<Tree>) -> Self::Decoder {
                ($(self.$index.columns(columns),)*)
            }
        }
        impl<$($name: Decode),*> Decode for ($($name,)*) {
            type Out = ($($name::Out,)*);
            fn decode(&self, cells: &mut Cells<'_>) -> Result<Self::Out> {
                Ok(($(self.$index.decode(cells)?,)*))
            }
        }
    };
}

/// Calls `tuples!` for every length. `row!` nests tuples to have more fields.
macro_rules! every_length {
    ([$($done:tt)*]) => {};
    ([$($done:tt)*] $name:ident $index:tt $($rest:tt)*) => {
        tuples!($($done)* $name $index);
        every_length!([$($done)* $name $index,] $($rest)*);
    };
}
every_length!([] A 0 B 1 C 2 D 3 E 4 F 5 G 6 H 7 I 8 J 9 K 10 L 11 M 12 N 13 O 14 P 15);
