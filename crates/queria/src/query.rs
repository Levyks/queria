use std::sync::Arc;

use crate::Error;
use crate::error::Result;
use crate::expr::{Assign, Cond, Expr, IntoCond, Operand, Order, OrderBy};
use crate::group::{Group, GroupKey, Totals};
use crate::link::{Children, WithMany};
use crate::node::{Body, Join, Node, Source, Subquery, Tree};
use crate::render::{Backend, Dialect, Renderer, Returning};
use crate::select::{Decode, Select};
use crate::table::{Cols, Table};
use crate::task::{
    self, Atomic, Change, Collect, Each, ExactlyOne, Fetch, First, Optional, Reader, Statement,
    Writer,
};
use crate::value::{Number, SqlType};
use crate::write::Written;

/// A query that hasn't run. It is a value: clone it, return it, or extend it in an `if`.
///
/// `C` is what lambdas receive, such as `Meters`, or `(Changes, Meters)` after a join.
#[derive(Clone)]
#[must_use = "a query does nothing until it runs, for example with `to_vec`"]
pub struct Query<C> {
    pub(crate) cols: C,
    pub(crate) body: Body,
}

/// A query with chosen columns, whose rows become `T`.
#[must_use = "a query does nothing until it runs, for example with `to_vec`"]
pub struct Selected<T, B> {
    pub(crate) body: Body,
    pub(crate) columns: Vec<Tree>,
    pub(crate) decoder: Arc<dyn Decode<Out = T>>,
    pub(crate) of: std::marker::PhantomData<fn() -> B>,
}

impl<T, B> Clone for Selected<T, B> {
    fn clone(&self) -> Self {
        Selected {
            body: self.body.clone(),
            columns: self.columns.clone(),
            decoder: self.decoder.clone(),
            of: self.of,
        }
    }
}

/// A query that locks the rows it reads, so it needs a transaction that writes.
#[must_use = "a query does nothing until it runs, for example with `to_vec`"]
pub struct Locked<T, B>(Selected<T, B>);

impl<T: Table> Query<T> {
    #[doc(hidden)]
    pub fn from_table() -> Self {
        let source = Source::new(T::INFO);
        Query { cols: T::at(source), body: Body::new(source) }
    }

    /// Also loads rows of another table for each row, with one more statement in total.
    ///
    /// `meters().with_many(|m| m.changes().filter(failed)).to_vec(db)`
    pub fn with_many<L: Children<Backend = T::Backend>>(
        self,
        f: impl FnOnce(T) -> L,
    ) -> WithMany<T::Row, L::Row, T::Backend> {
        let children = f(self.cols);
        WithMany::new(self.select(|t| t), children)
    }

    /// Changes the matching rows and returns how many there were.
    ///
    /// Name the columns with `set!`: `|c| set!(c { state: to, note: &note })`. Inside `#[queries]`
    /// they can be assigned as well: `|c| { c.state = to; c.attempts += 1; }`. Both make a list
    /// of `c.state.set(to)`. The query needs a filter, or `everything`.
    pub fn update<'a, D, I>(
        self,
        db: D,
        f: impl FnOnce(T) -> I,
    ) -> <T::Backend as Backend>::Output<'a, u64>
    where
        D: Writer<T::Backend> + 'a,
        I: IntoIterator<Item = Assign<T::Backend>>,
    {
        let set = self.assigned(f(self.cols));
        db.run(move |dialect| {
            let statement = update(dialect, &self.body, set, &[]);
            Change { statement, affected: 0, atomic: Atomic::No, finish: Ok }
        })
    }

    /// Like `update`, for one row at most. Returns whether there was one. If several
    /// match, none is changed and this is an error.
    pub fn update_one<'a, D, I>(
        self,
        db: D,
        f: impl FnOnce(T) -> I,
    ) -> <T::Backend as Backend>::Output<'a, bool>
    where
        D: Writer<T::Backend> + 'a,
        I: IntoIterator<Item = Assign<T::Backend>>,
    {
        let set = self.assigned(f(self.cols));
        db.run(move |dialect| {
            let statement = update(dialect, &self.body, set, &[]);
            Change { statement, affected: 0, atomic: Atomic::Write, finish: at_most_one }
        })
    }

    fn assigned(&self, set: impl IntoIterator<Item = Assign<T::Backend>>) -> Result<Assigned> {
        let checked = |assign: Assign<T::Backend>| {
            if assign.source.id != self.body.from.id || assign.source.path.is_some() {
                let message = "an update can only set columns of the table it updates";
                return Err(Error::Unsupported(message.to_owned()));
            }
            Ok((assign.column, assign.value))
        };
        set.into_iter().map(checked).collect()
    }

    /// Deletes the matching rows and returns how many there were. The query needs a
    /// filter, or `everything`.
    pub fn delete<'a, D>(self, db: D) -> <T::Backend as Backend>::Output<'a, u64>
    where
        D: Writer<T::Backend> + 'a,
    {
        db.run(move |dialect| {
            let statement = Some(Renderer::new(dialect).delete(&self.body, &[]));
            Change { statement, affected: 0, atomic: Atomic::No, finish: Ok }
        })
    }

    /// Like `delete`, for one row at most. If several match, none is deleted and this is
    /// an error.
    pub fn delete_one<'a, D>(self, db: D) -> <T::Backend as Backend>::Output<'a, bool>
    where
        D: Writer<T::Backend> + 'a,
    {
        db.run(move |dialect| {
            let statement = Some(Renderer::new(dialect).delete(&self.body, &[]));
            Change { statement, affected: 0, atomic: Atomic::Write, finish: at_most_one }
        })
    }

    /// The SQL and parameters of `update` and `update_one`, for logging and tests.
    pub fn update_sql<I>(&self, f: impl FnOnce(T) -> I) -> Result<Statement>
    where
        I: IntoIterator<Item = Assign<T::Backend>>,
    {
        let set = self.assigned(f(self.cols));
        update(T::Backend::DIALECT, &self.body, set, &[]).unwrap_or_else(sets_nothing)
    }

    /// The SQL and parameters of `delete` and `delete_one`, for logging and tests.
    pub fn delete_sql(&self) -> Result<Statement> {
        task::renderer::<T::Backend>().delete(&self.body, &[])
    }

    /// Chooses what an update or delete returns of each row, in the same statement:
    /// `changes().filter(...).returning(|c| c.seq).update(db, |c| [...])`.
    pub fn returning<S>(self, f: impl FnOnce(T) -> S) -> Changed<T, S::Out>
    where
        T::Backend: Returning,
        S: Select<T::Backend>,
    {
        let mut columns = Vec::new();
        let decoder = Arc::new(f(self.cols).columns(&mut columns));
        Changed { query: self, columns, decoder }
    }
}

/// An update or delete that returns something of each row. Made by [`Query::returning`].
#[must_use = "this does nothing until `update` or `delete`"]
pub struct Changed<T, R> {
    query: Query<T>,
    columns: Vec<Tree>,
    decoder: Arc<dyn Decode<Out = R>>,
}

impl<T: Table, R: Send + 'static> Changed<T, R> {
    /// Changes the matching rows and returns what was asked of each, as it is afterwards.
    /// The query needs a filter, or `everything`.
    pub fn update<'a, D, I>(
        self,
        db: D,
        f: impl FnOnce(T) -> I,
    ) -> <T::Backend as Backend>::Output<'a, Vec<R>>
    where
        D: Writer<T::Backend> + 'a,
        I: IntoIterator<Item = Assign<T::Backend>>,
    {
        let set = self.query.assigned(f(self.query.cols));
        db.run(move |dialect| {
            let statement = update(dialect, &self.query.body, set, &self.columns);
            self.written(statement)
        })
    }

    /// Deletes the matching rows and returns what was asked of each. The query needs a
    /// filter, or `everything`.
    pub fn delete<'a, D>(self, db: D) -> <T::Backend as Backend>::Output<'a, Vec<R>>
    where
        D: Writer<T::Backend> + 'a,
    {
        db.run(move |dialect| {
            let statement = Renderer::new(dialect).delete(&self.query.body, &self.columns);
            self.written(Some(statement))
        })
    }

    /// The SQL and parameters of `update`, for logging and tests.
    pub fn update_sql<I>(&self, f: impl FnOnce(T) -> I) -> Result<Statement>
    where
        I: IntoIterator<Item = Assign<T::Backend>>,
    {
        let set = self.query.assigned(f(self.query.cols));
        update(T::Backend::DIALECT, &self.query.body, set, &self.columns)
            .unwrap_or_else(sets_nothing)
    }

    /// The SQL and parameters of `delete`, for logging and tests.
    pub fn delete_sql(&self) -> Result<Statement> {
        task::renderer::<T::Backend>().delete(&self.query.body, &self.columns)
    }

    fn written(self, statement: Option<Result<Statement>>) -> Written<R, Vec<R>> {
        Written {
            statements: statement.into_iter().collect(),
            decoder: self.decoder,
            collect: Vec::new(),
        }
    }
}

/// The columns that an update sets.
type Assigned = Vec<(&'static str, Tree)>;

/// `None` if every assignment was behind an `if` that was false.
fn update(
    dialect: &'static dyn Dialect,
    body: &Body,
    set: Result<Assigned>,
    returning: &[Tree],
) -> Option<Result<Statement>> {
    match set {
        Ok(set) if set.is_empty() => None,
        set => Some(set.and_then(|set| Renderer::new(dialect).update(body, &set, returning))),
    }
}

/// Running such an update does nothing, so there is no statement to show.
fn sets_nothing() -> Result<Statement> {
    Err(Error::Unsupported("this update sets no column, so it sends nothing".to_owned()))
}

fn at_most_one(affected: u64) -> Result<bool> {
    if affected > 1 { Err(Error::TooManyRows) } else { Ok(affected == 1) }
}

impl<C: Cols> Query<C> {
    /// Keeps the rows that match. Several filters must all match.
    pub fn filter<R: IntoCond<C::Backend>>(mut self, f: impl FnOnce(C) -> R) -> Self {
        self.body.filter(f(self.cols.clone()).into_cond().tree);
        self
    }

    /// Allows `update` and `delete` to change every row.
    pub fn everything(mut self) -> Self {
        self.body.everything = true;
        self
    }

    /// Sorts. A second call sorts rows that the first one left equal.
    pub fn order_by<O: OrderBy<C::Backend>>(self, f: impl FnOnce(C) -> O) -> Self {
        self.sort(f, |order| order)
    }

    pub fn order_by_desc<O: OrderBy<C::Backend>>(self, f: impl FnOnce(C) -> O) -> Self {
        self.sort(f, Order::reversed)
    }

    fn sort<O: OrderBy<C::Backend>>(
        mut self,
        f: impl FnOnce(C) -> O,
        direction: impl Fn(Order<C::Backend>) -> Order<C::Backend>,
    ) -> Self {
        if self.body.sliced() {
            self.body.problem = Some("`order_by` after `take` or `skip`; sort first");
        }
        let orders = f(self.cols.clone()).orders();
        self.body.order.extend(orders.into_iter().map(|o| direction(o).sort));
        self
    }

    /// Pairs each row with the matching rows of another table.
    ///
    /// `changes().join(meters(), |c, m| c.meter_id == m.id)`. Filters on the other table's
    /// query become part of the condition.
    pub fn join<T, R>(self, other: Query<T>, on: impl FnOnce(C, T) -> R) -> Query<C::Out>
    where
        T: Table<Backend = C::Backend>,
        C: JoinWith<T>,
        R: IntoCond<C::Backend>,
    {
        let (left, table, body) = self.joined(false, other, on);
        Query { cols: left.with(table), body }
    }

    /// Like `join`, but keeps rows without a match. The other table's columns become
    /// `Option`.
    pub fn left_join<T, R>(self, other: Query<T>, on: impl FnOnce(C, T) -> R) -> Query<C::Out>
    where
        T: Table<Backend = C::Backend>,
        C: JoinWith<<T as Table>::Null>,
        R: IntoCond<C::Backend>,
    {
        let (left, _, body) = self.joined(true, other, on);
        let source = body.joins.last().expect("a join was just added").source;
        Query { cols: left.with(T::null_at(source)), body }
    }

    fn joined<T: Table<Backend = C::Backend>, R: IntoCond<C::Backend>>(
        self,
        left: bool,
        mut other: Query<T>,
        on: impl FnOnce(C, T) -> R,
    ) -> (C, T, Body) {
        let Query { cols, mut body } = self;
        if body.sliced() || body.distinct {
            body.problem = Some("`join` after `take`, `skip` or `distinct`; join first");
        }
        let plain = other.body.joins.is_empty()
            && other.body.group.is_empty()
            && !other.body.sliced()
            && !other.body.distinct;
        if !plain {
            body.problem = Some("the other side of a join can only have filters");
        }
        let mut conditions = vec![on(cols.clone(), other.cols).into_cond().tree];
        conditions.append(&mut other.body.filters);
        let on = crate::node::all(conditions);
        body.joins.push(Join { left, source: other.body.from, on });
        (cols, other.cols, body)
    }

    /// Makes one group per distinct key.
    pub fn group_by<K: GroupKey<C::Backend>>(
        mut self,
        f: impl FnOnce(C) -> K,
    ) -> Query<Group<K, C>> {
        let key = f(self.cols.clone());
        self.body = grouped(self.body);
        self.body.group = key.keys();
        Query { cols: Group::new(key, self.cols), body: self.body }
    }

    /// Treats all rows as one group, to select several aggregates at once:
    /// `changes().totals().select(|t| (t.count(), t.max(|c| c.seq))).one(db)`
    pub fn totals(self) -> Query<Totals<C>> {
        let mut body = grouped(self.body);
        body.order.clear();
        body.total = true;
        Query { cols: Totals(self.cols), body }
    }

    pub fn distinct(mut self) -> Self {
        self.body = distinct(self.body);
        self
    }

    /// Returns at most this many rows.
    pub fn take(mut self, count: u64) -> Self {
        take(&mut self.body, count);
        self
    }

    /// Leaves out the first rows.
    pub fn skip(mut self, count: u64) -> Self {
        skip(&mut self.body, count);
        self
    }

    /// Chooses what to return. See [`Select`].
    pub fn select<S: Select<C::Backend>>(
        self,
        f: impl FnOnce(C) -> S,
    ) -> Selected<S::Out, C::Backend> {
        let mut columns = Vec::new();
        let decoder = Arc::new(f(self.cols).columns(&mut columns));
        Selected { body: self.body, columns, decoder, of: std::marker::PhantomData }
    }

    /// A condition that is true when this query has rows. The query can use columns of the
    /// one around it.
    pub fn is_not_empty(self) -> Cond<C::Backend> {
        exists(self.body)
    }

    pub fn exists<'a, D>(self, db: D) -> <C::Backend as Backend>::Output<'a, bool>
    where
        D: Reader<C::Backend> + 'a,
    {
        db.run(move |dialect| scalar(Renderer::new(dialect).exists(&self.body)))
    }

    /// The SQL and parameters of `exists`, for logging and tests.
    pub fn exists_sql(&self) -> Result<Statement> {
        task::renderer::<C::Backend>().exists(&self.body)
    }

    /// The number of rows this query returns.
    pub fn count<'a, D>(self, db: D) -> <C::Backend as Backend>::Output<'a, i64>
    where
        D: Reader<C::Backend> + 'a,
    {
        db.run(move |dialect| scalar(self.counted(dialect)))
    }

    /// The SQL and parameters of `count`, for logging and tests.
    pub fn count_sql(&self) -> Result<Statement> {
        self.counted(C::Backend::DIALECT)
    }

    fn counted(&self, dialect: &'static dyn Dialect) -> Result<Statement> {
        // Only different rows are told apart by what is in them.
        let columns = if self.body.distinct {
            self.body.whole_rows()
        } else {
            vec![Tree::new(Node::Bool(true))]
        };
        Renderer::new(dialect).count(&self.body, &columns)
    }

    /// The smallest value, or `None` without rows.
    pub fn min<'a, D, O>(
        self,
        db: D,
        f: impl FnOnce(C) -> O,
    ) -> <C::Backend as Backend>::Output<'a, <O::Type as SqlType>::Null>
    where
        D: Reader<C::Backend> + 'a,
        O: Operand<Backend = C::Backend>,
    {
        self.totals().select(|t| t.min(f)).one(db)
    }

    /// The largest value, or `None` without rows.
    pub fn max<'a, D, O>(
        self,
        db: D,
        f: impl FnOnce(C) -> O,
    ) -> <C::Backend as Backend>::Output<'a, <O::Type as SqlType>::Null>
    where
        D: Reader<C::Backend> + 'a,
        O: Operand<Backend = C::Backend>,
    {
        self.totals().select(|t| t.max(f)).one(db)
    }

    /// The sum, or `None` without rows.
    pub fn sum<'a, D, O>(
        self,
        db: D,
        f: impl FnOnce(C) -> O,
    ) -> <C::Backend as Backend>::Output<'a, Option<<O::Type as Number>::Sum>>
    where
        D: Reader<C::Backend> + 'a,
        O: Operand<Backend = C::Backend>,
        O::Type: Number,
    {
        self.totals().select(|t| t.sum(f)).one(db)
    }
}

impl<K: GroupKey<C::Backend>, C: Cols> Query<Group<K, C>> {
    /// Keeps the groups that match. After `group_by`, `filter` does the same.
    pub fn having<R: IntoCond<C::Backend>>(mut self, f: impl FnOnce(Group<K, C>) -> R) -> Self {
        self.body.filter(f(self.cols.clone()).into_cond().tree);
        self
    }
}

fn grouped(mut body: Body) -> Body {
    if body.sliced() || body.distinct || body.total || !body.group.is_empty() {
        body.problem = Some("grouping twice, or after `take`, `skip` or `distinct`");
    }
    body
}

fn distinct(mut body: Body) -> Body {
    if body.sliced() {
        body.problem = Some("`distinct` after `take` or `skip`; call it first");
    }
    body.distinct = true;
    body
}

fn take(body: &mut Body, count: u64) {
    body.limit = Some(body.limit.map_or(count, |limit| limit.min(count)));
}

fn skip(body: &mut Body, count: u64) {
    body.offset = body.offset.saturating_add(count);
    // Like an iterator: `take(10).skip(3)` leaves 7.
    body.limit = body.limit.map(|limit| limit.saturating_sub(count));
}

pub(crate) fn exists<B>(body: Body) -> Cond<B> {
    Expr::of(Node::Exists(Arc::new(Subquery { body, columns: Vec::new() })))
}

/// One statement that returns one value.
fn scalar<T: SqlType>(statement: Result<Statement>) -> Fetch<T, ExactlyOne<T>> {
    Fetch {
        statement: Some(statement),
        decoder: Arc::new(crate::select::With(|cells| cells.read("(computed)"))),
        collect: ExactlyOne(Optional(None)),
    }
}

impl<T: Send + 'static, B: Backend> Selected<T, B> {
    pub fn distinct(mut self) -> Self {
        self.body = distinct(self.body);
        self
    }

    /// Returns at most this many rows.
    pub fn take(mut self, count: u64) -> Self {
        take(&mut self.body, count);
        self
    }

    /// Leaves out the first rows.
    pub fn skip(mut self, count: u64) -> Self {
        skip(&mut self.body, count);
        self
    }

    pub(crate) fn into_subquery(self) -> Subquery {
        Subquery { body: self.body, columns: self.columns }
    }

    /// Locks the rows until the transaction ends. Postgres can't lock the rows that links and
    /// `left_join` add, so there it locks the others.
    pub fn for_update(mut self) -> Locked<T, B> {
        self.body.locked = true;
        Locked(self)
    }

    /// The SQL and parameters of `to_vec`, for logging and tests. `first` adds `take(1)`,
    /// and `one` and `optional` add `take(2)`.
    pub fn to_sql(&self) -> Result<Statement> {
        task::renderer::<B>().select(&self.body, &self.columns)
    }

    fn fetch<C: Collect<T>>(self, dialect: &'static dyn Dialect, collect: C) -> Fetch<T, C> {
        let statement = Renderer::new(dialect).select(&self.body, &self.columns);
        Fetch { statement: Some(statement), decoder: self.decoder, collect }
    }

    pub fn exists<'a, D: Reader<B> + 'a>(self, db: D) -> B::Output<'a, bool> {
        db.run(move |dialect| scalar(Renderer::new(dialect).exists(&self.body)))
    }

    /// The SQL and parameters of `exists`, for logging and tests.
    pub fn exists_sql(&self) -> Result<Statement> {
        task::renderer::<B>().exists(&self.body)
    }

    /// The number of rows this query returns.
    pub fn count<'a, D: Reader<B> + 'a>(self, db: D) -> B::Output<'a, i64> {
        db.run(move |dialect| scalar(Renderer::new(dialect).count(&self.body, &self.columns)))
    }

    /// The SQL and parameters of `count`, for logging and tests.
    pub fn count_sql(&self) -> Result<Statement> {
        task::renderer::<B>().count(&self.body, &self.columns)
    }
}

impl<T: SqlType, B: Backend> Selected<T, B> {
    /// This query as a value inside another one. NULL when it has no rows. It must not
    /// have several.
    pub fn as_value(self) -> Expr<T::Null, B> {
        Expr::of(Node::Scalar(Arc::new(self.into_subquery())))
    }
}

/// The methods that run a query and return its rows. `$on` turns the receiver into a
/// `Selected`.
macro_rules! runners {
    ($access:ident, $row:ty, $backend:ty, |$self:ident| $on:expr) => {
        /// Every row.
        pub fn to_vec<'a, D: $access<$backend> + 'a>(
            $self,
            db: D,
        ) -> <$backend as Backend>::Output<'a, Vec<$row>> {
            db.run(move |dialect| $on.fetch(dialect, Vec::new()))
        }

        /// The first row, or `None`.
        pub fn first<'a, D: $access<$backend> + 'a>(
            $self,
            db: D,
        ) -> <$backend as Backend>::Output<'a, Option<$row>> {
            db.run(move |dialect| $on.take(1).fetch(dialect, First(None)))
        }

        /// The only row. None or several are an error.
        pub fn one<'a, D: $access<$backend> + 'a>(
            $self,
            db: D,
        ) -> <$backend as Backend>::Output<'a, $row> {
            db.run(move |dialect| $on.take(2).fetch(dialect, ExactlyOne(Optional(None))))
        }

        /// The only row, or `None`. Several are an error.
        pub fn optional<'a, D: $access<$backend> + 'a>(
            $self,
            db: D,
        ) -> <$backend as Backend>::Output<'a, Option<$row>> {
            db.run(move |dialect| $on.take(2).fetch(dialect, Optional(None)))
        }

        /// Calls a function for each row, without keeping them all in memory. An error
        /// stops it.
        pub fn each<'a, D, F>($self, db: D, f: F) -> <$backend as Backend>::Output<'a, ()>
        where
            D: $access<$backend> + 'a,
            F: FnMut($row) -> Result<()> + Send + 'a,
        {
            db.run(move |dialect| $on.fetch(dialect, Each(f)))
        }
    };
}

impl<T: Send + 'static, B: Backend> Selected<T, B> {
    runners!(Reader, T, B, |self| self);
}

impl<T: Send + 'static, B: Backend> Locked<T, B> {
    runners!(Writer, T, B, |self| self.0);

    /// The SQL and parameters of `to_vec`, for logging and tests. `first` adds `take(1)`,
    /// and `one` and `optional` add `take(2)`.
    pub fn to_sql(&self) -> Result<Statement> {
        self.0.to_sql()
    }
}

impl<C: Cols + Select<C::Backend>> Query<C> {
    runners!(Reader, C::Out, C::Backend, |self| self.select(|c| c));

    /// Locks the rows until the transaction ends. Postgres can't lock the rows that links and
    /// `left_join` add, so there it locks the others.
    pub fn for_update(self) -> Locked<C::Out, C::Backend> {
        self.select(|c| c).for_update()
    }

    /// The SQL and parameters of `to_vec`, for logging and tests. `first` adds `take(1)`,
    /// and `one` and `optional` add `take(2)`.
    pub fn to_sql(&self) -> Result<Statement> {
        self.clone().select(|c| c).to_sql()
    }
}

/// What lambdas receive after joining one more table.
pub trait JoinWith<T>: Cols {
    type Out: Cols<Backend = Self::Backend>;
    #[doc(hidden)]
    fn with(self, table: T) -> Self::Out;
}

impl<C: Table, T: Cols<Backend = C::Backend>> JoinWith<T> for C {
    type Out = (C, T);
    fn with(self, table: T) -> (C, T) {
        (self, table)
    }
}

macro_rules! table_tuple {
    ($($name:ident),*) => {
        impl<B: Backend, $($name: Cols<Backend = B>),*> Cols for ($($name,)*) {
            type Backend = B;
        }
    };
}
table_tuple!(C0, C1);
table_tuple!(C0, C1, C2);
table_tuple!(C0, C1, C2, C3);
table_tuple!(C0, C1, C2, C3, C4);
table_tuple!(C0, C1, C2, C3, C4, C5);
table_tuple!(C0, C1, C2, C3, C4, C5, C6);
table_tuple!(C0, C1, C2, C3, C4, C5, C6, C7);

macro_rules! longer_tuple {
    ($($name:ident $index:tt),*) => {
        impl<B: Backend, $($name: Cols<Backend = B>,)* T: Cols<Backend = B>> JoinWith<T>
            for ($($name,)*)
        {
            type Out = ($($name,)* T,);
            fn with(self, table: T) -> Self::Out {
                ($(self.$index,)* table,)
            }
        }
    };
}
longer_tuple!(C0 0, C1 1);
longer_tuple!(C0 0, C1 1, C2 2);
longer_tuple!(C0 0, C1 1, C2 2, C3 3);
longer_tuple!(C0 0, C1 1, C2 2, C3 3, C4 4);
longer_tuple!(C0 0, C1 1, C2 2, C3 3, C4 4, C5 5);
longer_tuple!(C0 0, C1 1, C2 2, C3 3, C4 4, C5 5, C6 6);
