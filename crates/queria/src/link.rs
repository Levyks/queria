//! Links from one row to many.

use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::expr::{Cond, Expr, IntoCond, Operand, OrderBy};
use crate::node::{Node, Source, Tree};
use crate::query::{Query, Selected, exists};
use crate::render::{Backend, Dialect, Renderer};
use crate::select::{Cells, Select};
use crate::table::{Cols, Table};
use crate::task::{Atomic, Reader, Statement, Task};
use crate::value::{Number, SqlType, Value};

/// The rows of another table that refer to this one, such as `m.changes()`.
///
/// Using it never runs a query by itself: it becomes a subquery of the one around it.
#[derive(Clone)]
pub struct Many<T> {
    query: Query<T>,
    parent: Tree,
    child: &'static str,
}

impl<T: Table> Many<T> {
    /// Rows of `T` whose `child` column holds the `key` of `parent`.
    #[doc(hidden)]
    pub fn new(child: &'static str, parent: Source, key: &'static str) -> Self {
        let parent = Arc::new(Node::Column(parent, key));
        Many { query: Query::from_table(), parent, child }
    }

    fn child(&self) -> Tree {
        Arc::new(Node::Column(self.query.body.from, self.child))
    }

    /// The query for the rows of one parent.
    fn linked(mut self) -> Query<T> {
        let same = Node::Compare(" = ", self.child(), self.parent);
        self.query.body.filters.insert(0, Arc::new(same));
        self.query
    }

    pub fn filter<R: IntoCond<T::Backend>>(mut self, f: impl FnOnce(T) -> R) -> Self {
        self.query = self.query.filter(f);
        self
    }

    pub fn order_by<O: OrderBy<T::Backend>>(mut self, f: impl FnOnce(T) -> O) -> Self {
        self.query = self.query.order_by(f);
        self
    }

    pub fn order_by_desc<O: OrderBy<T::Backend>>(mut self, f: impl FnOnce(T) -> O) -> Self {
        self.query = self.query.order_by_desc(f);
        self
    }

    /// Whether at least one row matches.
    pub fn any<R: IntoCond<T::Backend>>(self, f: impl FnOnce(T) -> R) -> Cond<T::Backend> {
        exists(self.filter(f).linked().body)
    }

    /// Whether there are rows at all.
    pub fn exist(self) -> Cond<T::Backend> {
        exists(self.linked().body)
    }

    pub fn count(self) -> Expr<i64, T::Backend> {
        let query = self.linked().totals().select(|t| t.count());
        Expr::of(Node::Scalar(Arc::new(query.into_subquery())))
    }

    /// The smallest value, NULL without rows.
    pub fn min<O: Operand<Backend = T::Backend>>(
        self,
        f: impl FnOnce(T) -> O,
    ) -> Expr<<O::Type as SqlType>::Null, T::Backend> {
        Expr::of(scalar(self.linked().totals().select(|t| t.min(f))))
    }

    /// The largest value, NULL without rows.
    pub fn max<O: Operand<Backend = T::Backend>>(
        self,
        f: impl FnOnce(T) -> O,
    ) -> Expr<<O::Type as SqlType>::Null, T::Backend> {
        Expr::of(scalar(self.linked().totals().select(|t| t.max(f))))
    }

    /// The sum, NULL without rows.
    pub fn sum<O>(
        self,
        f: impl FnOnce(T) -> O,
    ) -> Expr<Option<<O::Type as Number>::Sum>, T::Backend>
    where
        O: Operand<Backend = T::Backend>,
        O::Type: Number,
    {
        Expr::of(scalar(self.linked().totals().select(|t| t.sum(f))))
    }

    /// A value of the first row, NULL without rows. Sort first, or any row may be it:
    /// `m.changes().order_by_desc(|c| c.seq).first(|c| c.state)`
    pub fn first<O: Operand<Backend = T::Backend>>(
        self,
        f: impl FnOnce(T) -> O,
    ) -> Expr<<O::Type as SqlType>::Null, T::Backend> {
        let mut query = self.linked().take(1);
        let column = f(query.cols).to_tree();
        query.body.locked = false;
        let query = crate::node::Subquery { body: query.body, columns: vec![column] };
        Expr::of(Node::Scalar(Arc::new(query)))
    }

    /// Chooses what `with_many` loads for each row.
    pub fn select<S: Select<T::Backend>>(
        self,
        f: impl FnOnce(T) -> S,
    ) -> ManySelected<S::Out, T::Backend> {
        let child = self.child();
        ManySelected { parent: self.parent, child, query: self.query.select(f) }
    }
}

fn scalar<T: Send + 'static, B: Backend>(query: Selected<T, B>) -> Node {
    Node::Scalar(Arc::new(query.into_subquery()))
}

/// Linked rows with chosen columns, for `with_many`.
pub struct ManySelected<T, B> {
    query: Selected<T, B>,
    parent: Tree,
    child: Tree,
}

impl<T: Send + 'static, B: Backend> ManySelected<T, B> {
    /// The query for the rows of several parents.
    fn kind(&self) -> crate::Kind {
        self.child.kind().unwrap_or(crate::Kind::Text)
    }

    fn statement(&self, dialect: &'static dyn Dialect, keys: &[Value]) -> Result<Statement> {
        let kind = self.kind();
        let list = keys.iter().map(|k| Arc::new(Node::Param(k.clone(), kind))).collect();
        let mut body = self.query.body.clone();
        body.filters.insert(0, Arc::new(Node::InList(self.child.clone(), list)));
        Renderer::new(dialect).select(&body, &self.query.columns)
    }
}

/// What `with_many` accepts: `m.changes()`, filtered, sorted, or with a `select`.
pub trait Children {
    type Row: Send + 'static;
    type Backend: Backend;
    #[doc(hidden)]
    fn selected(self) -> ManySelected<Self::Row, Self::Backend>;
}

impl<T: Table> Children for Many<T> {
    type Row = T::Row;
    type Backend = T::Backend;
    fn selected(self) -> ManySelected<T::Row, T::Backend> {
        self.select(|t| t)
    }
}

impl<T: Send + 'static, B: Backend> Children for ManySelected<T, B> {
    type Row = T;
    type Backend = B;
    fn selected(self) -> Self {
        self
    }
}

/// A query that returns each row with a list of linked rows.
#[must_use = "a query does nothing until it runs, for example with `to_vec`"]
pub struct WithMany<P, C, B> {
    parents: Selected<P, B>,
    children: ManySelected<C, B>,
}

/// Keys per statement when loading children, where each is a parameter.
const KEYS: usize = 1024;

impl<P: Send + 'static, C: Send + 'static, B: Backend> WithMany<P, C, B> {
    pub(crate) fn new(
        mut parents: Selected<P, B>,
        children: impl Children<Row = C, Backend = B>,
    ) -> Self {
        let mut children = children.selected();
        if children.query.body.sliced() {
            children.query.body.problem =
                Some("`take` inside `with_many` would count rows of all parents together");
        }
        parents.columns.push(children.parent.clone());
        children.query.columns.insert(0, children.child.clone());
        WithMany { parents, children }
    }

    /// The SQL and parameters of `to_vec`, for logging and tests: the rows, and then their
    /// linked rows. The second needs keys that the first finds, so NULL stands for them.
    pub fn to_sql(&self) -> Result<[Statement; 2]> {
        Ok([self.parents.to_sql()?, self.children.statement(B::DIALECT, &[Value::Null])?])
    }

    /// Every row with its linked rows.
    pub fn to_vec<'a, D: Reader<B> + 'a>(self, db: D) -> B::Output<'a, Vec<(P, Vec<C>)>> {
        db.run(move |dialect| self.load(dialect, Ok))
    }

    /// The first row with its linked rows, or `None`.
    pub fn first<'a, D: Reader<B> + 'a>(mut self, db: D) -> B::Output<'a, Option<(P, Vec<C>)>> {
        self.parents = self.parents.take(1);
        db.run(move |dialect| self.load(dialect, |mut rows| Ok(rows.pop())))
    }

    /// The only row with its linked rows. None or several are an error.
    pub fn one<'a, D: Reader<B> + 'a>(mut self, db: D) -> B::Output<'a, (P, Vec<C>)> {
        self.parents = self.parents.take(2);
        db.run(move |dialect| {
            self.load(dialect, |mut rows| match rows.len() {
                0 => Err(Error::NoRows),
                1 => Ok(rows.remove(0)),
                _ => Err(Error::TooManyRows),
            })
        })
    }

    /// The only row with its linked rows, or `None`. Several are an error.
    pub fn optional<'a, D: Reader<B> + 'a>(mut self, db: D) -> B::Output<'a, Option<(P, Vec<C>)>> {
        self.parents = self.parents.take(2);
        db.run(move |dialect| {
            self.load(dialect, |mut rows| match rows.len() {
                0 | 1 => Ok(rows.pop()),
                _ => Err(Error::TooManyRows),
            })
        })
    }

    fn load<T, F>(self, dialect: &'static dyn Dialect, finish: F) -> Load<P, C, B, F>
    where
        F: FnOnce(Vec<(P, Vec<C>)>) -> Result<T>,
    {
        Load {
            dialect,
            parents: self.parents,
            step: Step::Start,
            children: self.children,
            rows: Vec::new(),
            by_key: HashMap::new(),
            keys: Vec::new(),
            sent: 0,
            finish,
            of: PhantomData,
        }
    }
}

/// What the statement that was sent last is about.
#[derive(PartialEq)]
enum Step {
    Start,
    Parents,
    Children,
}

struct Load<P, C, B, F> {
    dialect: &'static dyn Dialect,
    parents: Selected<P, B>,
    step: Step,
    children: ManySelected<C, B>,
    rows: Vec<(P, Vec<C>)>,
    by_key: HashMap<Value, usize>,
    keys: Vec<Value>,
    sent: usize,
    finish: F,
    of: PhantomData<fn() -> B>,
}

impl<P, C, B, F, T> Task for Load<P, C, B, F>
where
    P: Send + 'static,
    C: Send + 'static,
    B: Backend,
    T: Send,
    F: FnOnce(Vec<(P, Vec<C>)>) -> Result<T> + Send,
{
    type Output = T;

    fn atomic(&self) -> Atomic {
        Atomic::Read
    }

    fn next(&mut self) -> Result<Option<Statement>> {
        if self.step == Step::Start {
            self.step = Step::Parents;
            let parents = &self.parents;
            return Renderer::new(self.dialect).select(&parents.body, &parents.columns).map(Some);
        }
        self.step = Step::Children;
        let left = self.keys.len() - self.sent;
        let together = self.dialect.lists_are_arrays(left, self.children.kind());
        let now = if together { left } else { left.min(KEYS) };
        let keys = &self.keys[self.sent..self.sent + now];
        if keys.is_empty() {
            return Ok(None);
        }
        self.sent += keys.len();
        self.children.statement(self.dialect, keys).map(Some)
    }

    fn row(&mut self, cells: &mut Cells<'_>) -> Result<bool> {
        let unsupported = |message: &str| Err(Error::Unsupported(message.to_owned()));
        if self.step == Step::Parents {
            let row = self.parents.decoder.decode(cells)?;
            let key = cells.raw();
            if !matches!(key, Value::Null) {
                if self.by_key.insert(key.clone(), self.rows.len()).is_some() {
                    return unsupported("`with_many` needs rows with different keys");
                }
                self.keys.push(key);
            }
            self.rows.push((row, Vec::new()));
        } else {
            let key = cells.raw();
            let child = self.children.query.decoder.decode(cells)?;
            // The database may consider keys equal that differ in letter case.
            let Some(&index) = self.by_key.get(&key) else {
                return unsupported("`with_many` found a row whose key is written differently");
            };
            self.rows[index].1.push(child);
        }
        Ok(true)
    }

    fn start_over(&mut self) -> bool {
        self.step = Step::Start;
        self.rows.clear();
        self.by_key.clear();
        self.keys.clear();
        self.sent = 0;
        true
    }

    fn finish(self) -> Result<T> {
        (self.finish)(self.rows)
    }
}

impl<T: Table> Many<T> {
    /// The linked rows as a query, to combine them in ways this type doesn't have.
    pub fn as_query(self) -> Query<T>
    where
        T: Cols,
    {
        self.linked()
    }
}
