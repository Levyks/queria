//! Columns, expressions and conditions.

use std::marker::PhantomData;
use std::ops::{Add, Mul, Neg, Not, Sub};
use std::sync::Arc;

use crate::function::Function;
use crate::node::{self, Node, Sort, Source, Tree};
use crate::query::Selected;
use crate::render::Backend;
use crate::value::{Kind, Number, SqlType};

/// A column of a table in a query. It holds a name, not data.
pub struct Col<T, B> {
    pub(crate) source: Source,
    pub(crate) name: &'static str,
    of: PhantomData<fn() -> (T, B)>,
}

impl<T, B> Clone for Col<T, B> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T, B> Copy for Col<T, B> {}

impl<T, B> std::fmt::Debug for Col<T, B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.source.table.name, self.name)
    }
}

impl<T, B> Col<T, B> {
    #[doc(hidden)]
    pub fn new(source: Source, name: &'static str) -> Self {
        Col { source, name, of: PhantomData }
    }

    fn tree(&self) -> Tree {
        Arc::new(Node::Column(self.source, self.name))
    }
}

/// Something the database computes, with a result of type `T`.
pub struct Expr<T, B> {
    pub(crate) tree: Tree,
    of: PhantomData<fn() -> (T, B)>,
}

impl<T, B> From<Col<T, B>> for Expr<T, B>
where
    T: SqlType,
{
    fn from(column: Col<T, B>) -> Self {
        Expr::new(column.tree())
    }
}

/// A condition. Combine them with `&&`, `||` and `!`, or `and`, `or` and `!`.
pub type Cond<B> = Expr<bool, B>;

impl<T, B> Clone for Expr<T, B> {
    fn clone(&self) -> Self {
        Expr::new(self.tree.clone())
    }
}

impl<T, B> std::fmt::Debug for Expr<T, B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.tree.fmt(f)
    }
}

impl<T, B> Expr<T, B> {
    pub(crate) fn new(tree: Tree) -> Self {
        Expr { tree, of: PhantomData }
    }

    pub(crate) fn of(node: Node) -> Self {
        Expr::new(Arc::new(node))
    }

    fn tree(&self) -> Tree {
        self.tree.clone()
    }

    /// `kind` is the one of the first argument.
    pub(crate) fn call(function: Function, kind: Kind, args: Vec<Tree>) -> Self {
        Expr::of(Node::Function(function, kind, args))
    }
}

/// A column or an expression.
#[diagnostic::on_unimplemented(message = "`{Self}` is not a column or an expression")]
pub trait Operand: Clone {
    type Type: SqlType;
    type Backend: Backend;
    #[doc(hidden)]
    fn to_tree(&self) -> Tree;
}

impl<T: SqlType, B: Backend> Operand for Col<T, B> {
    type Type = T;
    type Backend = B;
    fn to_tree(&self) -> Tree {
        self.tree()
    }
}

impl<T: SqlType, B: Backend> Operand for Expr<T, B> {
    type Type = T;
    type Backend = B;
    fn to_tree(&self) -> Tree {
        self.tree()
    }
}

/// What a column whose type is `T` can be compared with.
#[diagnostic::on_unimplemented(
    message = "this column holds `{T}`, which can't be compared with `{Self}`",
    label = "expected something like `{T}`",
    note = "an `Option` is ambiguous: use `if let` to skip a filter, or `.is_null()` to find NULL"
)]
pub trait Comparable<T, B> {
    #[doc(hidden)]
    fn into_side(self) -> Tree;
}

/// What can be written where the database expects a `T`.
#[diagnostic::on_unimplemented(
    message = "`{T}` is needed here, not `{Self}`",
    label = "expected something like `{T}`"
)]
pub trait IntoExpr<T, B> {
    #[doc(hidden)]
    fn into_tree(self) -> Tree;
}

/// What `coalesce` accepts for a `T`: a value, or something in the database, which may be
/// NULL itself.
#[diagnostic::on_unimplemented(
    message = "`{T}` is needed here, not `{Self}`",
    label = "expected something like `{T}`"
)]
pub trait Fallback<T, B> {
    /// The type of the result.
    type Out: SqlType;
    #[doc(hidden)]
    fn into_fallback(self) -> Tree;
}

fn param<T: SqlType>(value: &T) -> Tree {
    Arc::new(Node::Param(value.to_value(), T::KIND))
}

fn text(value: &str) -> Tree {
    param(&value.to_owned())
}

impl<T: SqlType<Base = T>, B> Comparable<T, B> for T {
    fn into_side(self) -> Tree {
        param(&self)
    }
}
impl<T: SqlType<Base = T>, B> Comparable<T, B> for &T {
    fn into_side(self) -> Tree {
        param(self)
    }
}
impl<T: SqlType<Base = T>, B> Comparable<T, B> for &&T {
    fn into_side(self) -> Tree {
        param(*self)
    }
}
impl<B> Comparable<String, B> for &str {
    fn into_side(self) -> Tree {
        text(self)
    }
}
impl<B> Comparable<String, B> for &&str {
    fn into_side(self) -> Tree {
        text(self)
    }
}

impl<T: SqlType<Base = T>, B> IntoExpr<T, B> for T {
    fn into_tree(self) -> Tree {
        param(&self)
    }
}
impl<T: SqlType<Base = T>, B> IntoExpr<Option<T>, B> for T {
    fn into_tree(self) -> Tree {
        param(&self)
    }
}
impl<T: SqlType<Base = T>, B> IntoExpr<Option<T>, B> for Option<T> {
    fn into_tree(self) -> Tree {
        param(&self)
    }
}
impl<T: SqlType<Base = T>, B> IntoExpr<Option<T>, B> for &Option<T> {
    fn into_tree(self) -> Tree {
        param(self)
    }
}
impl<T: SqlType<Base = T>, B> IntoExpr<T, B> for &T {
    fn into_tree(self) -> Tree {
        param(self)
    }
}
impl<T: SqlType<Base = T>, B> IntoExpr<Option<T>, B> for &T {
    fn into_tree(self) -> Tree {
        param(self)
    }
}
impl<B> IntoExpr<String, B> for &str {
    fn into_tree(self) -> Tree {
        text(self)
    }
}
impl<B> IntoExpr<Option<String>, B> for &str {
    fn into_tree(self) -> Tree {
        text(self)
    }
}

impl<T: SqlType<Base = T>, B> Fallback<T, B> for T {
    type Out = T;
    fn into_fallback(self) -> Tree {
        param(&self)
    }
}
impl<T: SqlType<Base = T>, B> Fallback<T, B> for &T {
    type Out = T;
    fn into_fallback(self) -> Tree {
        param(self)
    }
}
impl<B> Fallback<String, B> for &str {
    type Out = String;
    fn into_fallback(self) -> Tree {
        text(self)
    }
}

/// Implements the same methods for columns and expressions. They are inherent, so they
/// need no import and win over the ones `#[queries]` falls back to for ordinary values.
macro_rules! both {
    ($($kind:ident)*) => { $(
        impl<T: SqlType, B> Comparable<T::Base, B> for $kind<T, B> {
            fn into_side(self) -> Tree { self.tree() }
        }
        impl<T: SqlType, B> Comparable<T::Base, B> for &$kind<T, B> {
            fn into_side(self) -> Tree { self.tree() }
        }
        impl<T: SqlType, B> IntoExpr<T, B> for $kind<T, B> {
            fn into_tree(self) -> Tree { self.tree() }
        }
        impl<T: SqlType<Base = T>, B> IntoExpr<Option<T>, B> for $kind<T, B> {
            fn into_tree(self) -> Tree { self.tree() }
        }

        impl<T: SqlType, B> Fallback<T::Base, B> for $kind<T, B> {
            type Out = T;
            fn into_fallback(self) -> Tree { self.tree() }
        }

        both!(@compare $kind
            eq q_eq " = " "Equal. Never true for NULL.",
            ne q_ne " <> " "Not equal. Not true for NULL either; see `is_distinct_from`.",
            lt q_lt " < " "Less than.",
            le q_le " <= " "Less than or equal.",
            gt q_gt " > " "Greater than.",
            ge q_ge " >= " "Greater than or equal.");

        impl<T: SqlType, B> $kind<T, B> {
            /// Different, where NULL differs from every value but not from NULL.
            pub fn is_distinct_from<R: IntoExpr<Option<T::Base>, B>>(&self, other: R) -> Cond<B> {
                let args = vec![self.tree(), other.into_tree()];
                Expr::call(Function::IsDistinctFrom, T::KIND, args)
            }

            /// Between two values, both included.
            pub fn between<L, H>(&self, low: L, high: H) -> Cond<B>
            where
                L: Comparable<T::Base, B>,
                H: Comparable<T::Base, B>,
            {
                let low = Node::Compare(" >= ", self.tree(), low.into_side());
                let high = Node::Compare(" <= ", self.tree(), high.into_side());
                Expr::new(node::all(vec![Arc::new(low), Arc::new(high)]))
            }

            /// Equal to one of the values in a list or a query. An empty list matches
            /// nothing.
            pub fn is_in<L: InList<T::Base, B>>(&self, list: L) -> Cond<B> {
                Expr::new(list.test(self.tree()))
            }

            pub fn is_null(&self) -> Cond<B> {
                Expr::of(Node::IsNull(self.tree()))
            }

            pub fn is_not_null(&self) -> Cond<B> {
                Expr::of(Node::IsNotNull(self.tree()))
            }

            /// This value, or another where it is NULL.
            pub fn coalesce<R: Fallback<T::Base, B>>(&self, other: R) -> Expr<R::Out, B> {
                let args = vec![self.tree(), other.into_fallback()];
                Expr::call(Function::Coalesce, T::KIND, args)
            }

            /// The same value, with a type that allows NULL.
            pub fn nullable(&self) -> Expr<T::Null, B> {
                Expr::new(self.tree())
            }

            pub fn asc(&self) -> Order<B> {
                Order::new(self.tree(), false)
            }

            pub fn desc(&self) -> Order<B> {
                Order::new(self.tree(), true)
            }
        }

        both!(@math $kind Add add " + ", Sub sub " - ", Mul mul " * ");

        impl<T: Number, B> Neg for $kind<T, B> {
            type Output = Expr<T, B>;
            fn neg(self) -> Expr<T, B> {
                Expr::of(Node::Template("(-{0})", vec![self.tree()], false))
            }
        }

        impl<B> $kind<bool, B> {
            pub fn and<C: IntoCond<B>>(&self, other: C) -> Cond<B> {
                Expr::new(node::all(vec![self.tree(), other.into_cond().tree]))
            }

            pub fn or<C: IntoCond<B>>(&self, other: C) -> Cond<B> {
                Expr::new(node::any(vec![self.tree(), other.into_cond().tree]))
            }

            #[doc(hidden)]
            pub fn q_and<C: IntoCond<B>>(&self, other: impl FnOnce() -> C) -> Cond<B> {
                self.and(other())
            }

            #[doc(hidden)]
            pub fn q_or<C: IntoCond<B>>(&self, other: impl FnOnce() -> C) -> Cond<B> {
                self.or(other())
            }
        }

        impl<B> Not for $kind<bool, B> {
            type Output = Cond<B>;
            fn not(self) -> Cond<B> {
                let tree = self.tree();
                Expr::of(match &*tree {
                    Node::Bool(value) => Node::Bool(!value),
                    _ => Node::Not(tree),
                })
            }
        }

        impl<B> IntoCond<B> for $kind<bool, B> {
            fn into_cond(self) -> Cond<B> { Expr::new(self.tree()) }
        }
    )* };
    (@compare $kind:ident $($name:ident $hidden:ident $operator:literal $doc:literal),*) => {
        impl<T: SqlType, B> $kind<T, B> { $(
            #[doc = $doc]
            pub fn $name<R: Comparable<T::Base, B>>(&self, other: R) -> Cond<B> {
                Expr::of(Node::Compare($operator, self.tree(), other.into_side()))
            }

            #[doc(hidden)]
            pub fn $hidden<R: Comparable<T::Base, B> + Clone>(&self, other: &R) -> Cond<B> {
                self.$name(other.clone())
            }
        )* }
    };
    (@math $kind:ident $($trait:ident $name:ident $operator:literal),*) => { $(
        impl<T: Number, B, R: IntoExpr<T, B>> $trait<R> for $kind<T, B> {
            type Output = Expr<T, B>;
            fn $name(self, other: R) -> Expr<T, B> {
                Expr::of(Node::Math($operator, self.tree(), other.into_tree()))
            }
        }
    )* };
}
both!(Col Expr);

/// What a filter can return: a condition, a boolean column or a plain `bool`.
#[diagnostic::on_unimplemented(message = "a filter needs a condition, not `{Self}`")]
pub trait IntoCond<B> {
    fn into_cond(self) -> Cond<B>;
}

impl<B> IntoCond<B> for bool {
    fn into_cond(self) -> Cond<B> {
        Expr::of(Node::Bool(self))
    }
}

impl<B> Expr<bool, B> {
    /// True when every condition is, so an empty list is true.
    pub fn all(conditions: impl IntoIterator<Item = Cond<B>>) -> Cond<B> {
        Expr::new(node::all(conditions.into_iter().map(|c| c.tree).collect()))
    }

    /// True when at least one condition is, so an empty list is false.
    pub fn any(conditions: impl IntoIterator<Item = Cond<B>>) -> Cond<B> {
        Expr::new(node::any(conditions.into_iter().map(|c| c.tree).collect()))
    }
}

/// A list of values, or a query that selects one column.
pub trait InList<T, B> {
    #[doc(hidden)]
    fn test(self, tree: Tree) -> Tree;
}

impl<T, B, I> InList<T, B> for I
where
    I: IntoIterator,
    I::Item: Comparable<T, B>,
{
    fn test(self, tree: Tree) -> Tree {
        let list: Vec<_> = self.into_iter().map(Comparable::into_side).collect();
        Arc::new(if list.is_empty() { Node::Bool(false) } else { Node::InList(tree, list) })
    }
}

/// Only columns that can't be NULL: SQL's `NOT IN` matches nothing once the query returns
/// one NULL.
impl<T: SqlType<Base = T>, B: Backend> InList<T, B> for Selected<T, B> {
    fn test(self, tree: Tree) -> Tree {
        Arc::new(Node::InQuery(tree, Arc::new(self.into_subquery())))
    }
}

/// How to sort by one expression.
pub struct Order<B> {
    pub(crate) sort: Sort,
    of: PhantomData<fn() -> B>,
}

impl<B> Order<B> {
    fn new(by: Tree, descending: bool) -> Self {
        Order { sort: Sort { by, descending, nulls_first: None }, of: PhantomData }
    }

    /// Without this and `nulls_last`, the database decides.
    pub fn nulls_first(mut self) -> Self {
        self.sort.nulls_first = Some(true);
        self
    }

    pub fn nulls_last(mut self) -> Self {
        self.sort.nulls_first = Some(false);
        self
    }

    pub(crate) fn reversed(mut self) -> Self {
        self.sort.descending = !self.sort.descending;
        self
    }
}

/// What `order_by` accepts: a column, an expression, `.desc()`, or a tuple of them.
#[diagnostic::on_unimplemented(message = "can't sort by `{Self}`")]
pub trait OrderBy<B> {
    #[doc(hidden)]
    fn orders(self) -> Vec<Order<B>>;
}

impl<B> OrderBy<B> for Order<B> {
    fn orders(self) -> Vec<Order<B>> {
        vec![self]
    }
}

impl<O: Operand> OrderBy<O::Backend> for O {
    fn orders(self) -> Vec<Order<O::Backend>> {
        vec![Order::new(self.to_tree(), false)]
    }
}

macro_rules! order_tuple {
    ($($name:ident $index:tt),*) => {
        impl<B, $($name: OrderBy<B>),*> OrderBy<B> for ($($name,)*) {
            fn orders(self) -> Vec<Order<B>> {
                let mut all = Vec::new();
                $(all.extend(self.$index.orders());)*
                all
            }
        }
    };
}
order_tuple!(O0 0, O1 1);
order_tuple!(O0 0, O1 1, O2 2);
order_tuple!(O0 0, O1 1, O2 2, O3 3);

/// `column = value` in an update.
pub struct Assign<B> {
    pub(crate) source: Source,
    pub(crate) column: &'static str,
    pub(crate) value: Tree,
    of: PhantomData<fn() -> B>,
}

impl<T: SqlType, B> Col<T, B> {
    /// Sets this column in an `update`. `set!` also takes an `Option<&str>`.
    pub fn set<V: IntoExpr<T, B>>(self, value: V) -> Assign<B> {
        Assign { source: self.source, column: self.name, value: value.into_tree(), of: PhantomData }
    }
}

/// `column: value` in `insert!` and `set!`. They also take an `Option` of a reference, such as
/// the `Option<&str>` of `name.as_deref()`.
///
/// As one more [`IntoExpr`], that would leave `column: None` without a type. So the macros call
/// `Given::new(column, value).set()`, for which the compiler first tries [`SetValue`], where
/// `None` has only one meaning. Only for a value that can't be that, it goes on to
/// [`SetBorrowed`], as that one is for `&Given`.
pub struct Given<T, B, V> {
    column: Col<T, B>,
    value: V,
}

impl<T, B, V> Given<T, B, V> {
    pub fn new(column: Col<T, B>, value: V) -> Self {
        Given { column, value }
    }
}

pub trait SetValue<B> {
    fn set(self) -> Assign<B>;
}
impl<T: SqlType, B, V: IntoExpr<T, B>> SetValue<B> for Given<T, B, V> {
    fn set(self) -> Assign<B> {
        self.column.set(self.value)
    }
}

pub trait SetBorrowed<T, B, V> {
    /// The condition is here, so that a value of a wrong type is reported as such.
    fn set(self) -> Assign<B>
    where
        V: Borrowed<T, B>;
}
impl<T: SqlType, B, V> SetBorrowed<T, B, V> for &Given<T, B, V> {
    fn set(self) -> Assign<B>
    where
        V: Borrowed<T, B>,
    {
        let Col { source, name, .. } = self.column;
        Assign { source, column: name, value: self.value.to_param(), of: PhantomData }
    }
}

/// An `Option` of a reference, for a column that holds an `Option<T>`.
#[diagnostic::on_unimplemented(
    message = "`{T}` is needed here, not `{Self}`",
    label = "expected something like `{T}`"
)]
pub trait Borrowed<T, B> {
    fn to_param(&self) -> Tree;
}
#[diagnostic::do_not_recommend]
impl<B> Borrowed<Option<String>, B> for Option<&str> {
    fn to_param(&self) -> Tree {
        param(&self.map(str::to_owned))
    }
}
#[diagnostic::do_not_recommend]
impl<T: SqlType<Base = T>, B> Borrowed<Option<T>, B> for Option<&T> {
    fn to_param(&self) -> Tree {
        self.map_or_else(|| param(&None::<T>), param)
    }
}

/// A plain value or an expression, where the type isn't known from elsewhere.
pub trait Literal<B> {
    type Type: SqlType;
    #[doc(hidden)]
    fn literal(self) -> Tree;
}

impl<T: SqlType, B> Literal<B> for T {
    type Type = T;
    fn literal(self) -> Tree {
        param(&self)
    }
}
impl<B> Literal<B> for &str {
    type Type = String;
    fn literal(self) -> Tree {
        text(self)
    }
}
impl<T: SqlType, B> Literal<B> for Col<T, B> {
    type Type = T;
    fn literal(self) -> Tree {
        self.tree()
    }
}
impl<T: SqlType, B> Literal<B> for Expr<T, B> {
    type Type = T;
    fn literal(self) -> Tree {
        self.tree
    }
}

/// A Rust value as an expression, for example to select a constant.
pub fn value<V: Literal<B>, B>(value: V) -> Expr<V::Type, B> {
    Expr::new(value.literal())
}

/// Chooses a value by the first condition that is true.
///
/// `case(c.state == Failed, 1).when(c.state == Sent, 2).otherwise(0)`
pub fn case<C, V, B>(condition: C, value: V) -> Case<V::Type, B>
where
    C: IntoCond<B>,
    V: Literal<B>,
{
    Case { branches: vec![(condition.into_cond().tree, value.literal())], of: PhantomData }
}

/// An unfinished [`case`].
#[must_use = "finish it with `otherwise` or `or_null`"]
pub struct Case<T, B> {
    branches: Vec<(Tree, Tree)>,
    of: PhantomData<fn() -> (T, B)>,
}

impl<T: SqlType, B> Case<T, B> {
    pub fn when<C: IntoCond<B>, V: IntoExpr<T, B>>(mut self, condition: C, value: V) -> Self {
        self.branches.push((condition.into_cond().tree, value.into_tree()));
        self
    }

    pub fn otherwise<V: IntoExpr<T, B>>(self, value: V) -> Expr<T, B> {
        Expr::of(Node::Case(self.branches, Some(value.into_tree())))
    }

    /// NULL when no condition is true.
    pub fn or_null(self) -> Expr<T::Null, B> {
        Expr::of(Node::Case(self.branches, None))
    }
}
