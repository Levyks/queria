//! The tree a query is kept in until it runs.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::function::Function;
use crate::table::TableInfo;
use crate::value::{Kind, SqlType, Value};

pub type Tree = Arc<Node>;

/// What an insert puts into a column.
#[derive(Clone, Debug)]
pub enum Cell {
    Value(Value, Kind),
    /// Something the database computes.
    Computed(Tree),
}

impl Cell {
    pub fn of<T: SqlType>(value: &T) -> Self {
        Cell::Value(value.to_value(), T::KIND)
    }
}

impl From<Tree> for Cell {
    fn from(tree: Tree) -> Self {
        // It was usually made just for this, so its value can be taken out.
        match Arc::try_unwrap(tree) {
            Ok(Node::Param(value, kind)) => Cell::Value(value, kind),
            Ok(node) => Cell::Computed(Arc::new(node)),
            Err(shared) => match &*shared {
                Node::Param(value, kind) => Cell::Value(value.clone(), *kind),
                _ => Cell::Computed(shared),
            },
        }
    }
}

#[derive(Debug)]
pub enum Node {
    Column(Source, &'static str),
    Param(Value, Kind),
    Bool(bool),
    Compare(&'static str, Tree, Tree),
    Math(&'static str, Tree, Tree),
    All(Vec<Tree>),
    Any(Vec<Tree>),
    Not(Tree),
    IsNull(Tree),
    IsNotNull(Tree),
    InList(Tree, Vec<Tree>),
    InQuery(Tree, Arc<Subquery>),
    Exists(Arc<Subquery>),
    Scalar(Arc<Subquery>),
    /// The kind is the one of the first argument.
    Function(Function, Kind, Vec<Tree>),
    /// SQL text with `{0}`, `{1}`, ... for the arguments, and whether it is a condition.
    Template(&'static str, Vec<Tree>, bool),
    Case(Vec<(Tree, Tree)>, Option<Tree>),
    CountRows,
}

#[derive(Debug)]
pub struct Subquery {
    pub body: Body,
    pub columns: Vec<Tree>,
}

/// One use of a table in a query, or a table reached from one through links.
#[derive(Clone, Copy, Debug)]
pub struct Source {
    pub(crate) id: u64,
    pub(crate) table: &'static TableInfo,
    pub(crate) path: Option<&'static Path>,
}

/// The links followed from a table in the query. Interned, so that a column stays
/// `Copy` and two uses of one link share a join. There are as many as the program has
/// distinct chains of links.
#[derive(Debug)]
pub struct Path {
    pub parent: Option<&'static Path>,
    pub link: Link,
}

/// A column that holds another table's key.
#[derive(Clone, Copy, Debug)]
pub struct Link {
    pub table: &'static TableInfo,
    pub from: &'static str,
    pub to: &'static str,
}

impl Source {
    pub fn new(table: &'static TableInfo) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Source { id: NEXT.fetch_add(1, Ordering::Relaxed), table, path: None }
    }

    pub fn follow(self, link: Link) -> Self {
        type Key = (usize, usize, &'static str, &'static str);
        static PATHS: OnceLock<Mutex<HashMap<Key, &'static Path>>> = OnceLock::new();
        let address = |p: Option<&'static Path>| p.map_or(0, |p| std::ptr::from_ref(p) as usize);
        let key = (address(self.path), std::ptr::from_ref(link.table) as usize, link.from, link.to);
        let mut paths = PATHS
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let path = *paths
            .entry(key)
            .or_insert_with(|| Box::leak(Box::new(Path { parent: self.path, link })));
        Source { id: self.id, table: link.table, path: Some(path) }
    }

    /// The table the last link was followed from.
    pub(crate) fn before(self, path: &'static Path) -> Source {
        Source { path: path.parent, ..self }
    }
}

#[derive(Clone, Debug)]
pub struct Join {
    pub left: bool,
    pub source: Source,
    pub on: Tree,
}

#[derive(Clone, Debug)]
pub struct Sort {
    pub by: Tree,
    pub descending: bool,
    pub nulls_first: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct Body {
    pub from: Source,
    pub joins: Vec<Join>,
    pub filters: Vec<Tree>,
    pub group: Vec<Tree>,
    pub having: Vec<Tree>,
    pub order: Vec<Sort>,
    pub limit: Option<u64>,
    pub offset: u64,
    pub distinct: bool,
    pub locked: bool,
    /// All rows are one group, without a `GROUP BY`.
    pub total: bool,
    /// `everything()` was called.
    pub everything: bool,
    /// Something that can't be written as one statement. Reported when the query runs,
    /// so that building one never fails.
    pub problem: Option<&'static str>,
}

impl Body {
    pub fn new(from: Source) -> Self {
        Body {
            from,
            joins: Vec::new(),
            filters: Vec::new(),
            group: Vec::new(),
            having: Vec::new(),
            order: Vec::new(),
            limit: None,
            offset: 0,
            distinct: false,
            locked: false,
            total: false,
            everything: false,
            problem: None,
        }
    }

    pub fn sliced(&self) -> bool {
        self.limit.is_some() || self.offset > 0
    }

    pub fn filter(&mut self, filter: Tree) {
        if self.sliced() {
            self.problem = Some("`filter` after `take` or `skip`; filter first");
        }
        if matches!(*filter, Node::Bool(true)) {
            return;
        }
        // After grouping, a filter is about groups.
        if self.total || !self.group.is_empty() {
            self.having.push(filter);
        } else {
            self.filters.push(filter);
        }
    }

    pub fn sources(&self) -> impl Iterator<Item = Source> + '_ {
        std::iter::once(self.from).chain(self.joins.iter().map(|j| j.source))
    }

    /// Every column of its tables, or what it is grouped by.
    pub fn whole_rows(&self) -> Vec<Tree> {
        if !self.group.is_empty() {
            return self.group.clone();
        }
        let columns = |source: Source| {
            source.table.columns.iter().map(move |c| Arc::new(Node::Column(source, c.name)))
        };
        self.sources().flat_map(columns).collect()
    }

    /// Calls `f` for every tree directly in this query.
    fn trees<'a>(&'a self, f: &mut dyn FnMut(&'a Tree)) {
        self.joins.iter().for_each(|j| f(&j.on));
        self.filters.iter().chain(&self.group).chain(&self.having).for_each(&mut *f);
        self.order.iter().for_each(|o| f(&o.by));
    }

    /// Calls `f` for every column used, in nested queries too.
    pub fn each_source(&self, f: &mut dyn FnMut(Source)) {
        self.trees(&mut |tree| tree.each_source(f));
    }
}

impl Node {
    /// Whether this is true or false by itself, and not a value that is.
    pub fn is_condition(&self) -> bool {
        match self {
            Node::Compare(..)
            | Node::All(_)
            | Node::Any(_)
            | Node::Not(_)
            | Node::IsNull(_)
            | Node::IsNotNull(_)
            | Node::InList(..)
            | Node::InQuery(..)
            | Node::Exists(_) => true,
            Node::Function(function, ..) => matches!(
                function,
                Function::Contains
                    | Function::StartsWith
                    | Function::EndsWith
                    | Function::IsDistinctFrom
            ),
            Node::Template(_, _, condition) => *condition,
            _ => false,
        }
    }

    /// What it is, where the tree tells.
    pub fn kind(&self) -> Option<Kind> {
        use Function::*;
        match self {
            Node::Column(source, name) => {
                source.table.columns.iter().find(|c| c.name == *name).map(|c| c.kind)
            }
            Node::Param(_, kind) => Some(*kind),
            Node::Bool(_) => Some(Kind::Bool),
            Node::Math(_, a, b) => a.kind().or_else(|| b.kind()),
            Node::CountRows => Some(Kind::Int),
            Node::Function(function, kind, _) => match function {
                ToText => Some(Kind::Text),
                ToFloat | Divide | Average => Some(Kind::Float),
                CharCount | ToInteger | Year | Month | Day | Hour | Minute | Second
                | SecondsSince | CountDistinct | CountWhere => Some(Kind::Int),
                Contains | StartsWith | EndsWith | IsDistinctFrom | IsTrue => Some(Kind::Bool),
                _ => Some(*kind),
            },
            Node::Case(branches, _) => branches.first().and_then(|(_, then)| then.kind()),
            node if node.is_condition() => Some(Kind::Bool),
            _ => None,
        }
    }

    /// Whether it follows a link or has a query in it, and so needs more than one row.
    pub fn has_query(&self) -> bool {
        match self {
            Node::Column(source, _) => source.path.is_some(),
            Node::Param(..) | Node::Bool(_) | Node::CountRows => false,
            Node::InQuery(..) | Node::Exists(_) | Node::Scalar(_) => true,
            Node::Compare(_, a, b) | Node::Math(_, a, b) => a.has_query() || b.has_query(),
            Node::All(list)
            | Node::Any(list)
            | Node::Function(_, _, list)
            | Node::Template(_, list, _) => list.iter().any(|n| n.has_query()),
            Node::Not(a) | Node::IsNull(a) | Node::IsNotNull(a) => a.has_query(),
            Node::InList(a, list) => a.has_query() || list.iter().any(|n| n.has_query()),
            Node::Case(branches, otherwise) => {
                branches.iter().any(|(when, then)| when.has_query() || then.has_query())
                    || otherwise.as_ref().is_some_and(|n| n.has_query())
            }
        }
    }

    pub fn each_source(&self, f: &mut dyn FnMut(Source)) {
        match self {
            Node::Column(source, _) => f(*source),
            Node::Param(..) | Node::Bool(_) | Node::CountRows => {}
            Node::Compare(_, a, b) | Node::Math(_, a, b) => {
                a.each_source(f);
                b.each_source(f);
            }
            Node::All(list)
            | Node::Any(list)
            | Node::Function(_, _, list)
            | Node::Template(_, list, _) => list.iter().for_each(|n| n.each_source(f)),
            Node::Not(a) | Node::IsNull(a) | Node::IsNotNull(a) => a.each_source(f),
            Node::InList(a, list) => {
                a.each_source(f);
                list.iter().for_each(|n| n.each_source(f));
            }
            Node::InQuery(a, query) => {
                a.each_source(f);
                query.each_source(f);
            }
            Node::Exists(query) | Node::Scalar(query) => query.each_source(f),
            Node::Case(branches, otherwise) => {
                for (when, then) in branches {
                    when.each_source(f);
                    then.each_source(f);
                }
                if let Some(otherwise) = otherwise {
                    otherwise.each_source(f);
                }
            }
        }
    }
}

impl Subquery {
    fn each_source(&self, f: &mut dyn FnMut(Source)) {
        self.columns.iter().for_each(|c| c.each_source(f));
        self.body.each_source(f);
    }
}

pub fn all(list: Vec<Tree>) -> Tree {
    combine(list, true)
}

pub fn any(list: Vec<Tree>) -> Tree {
    combine(list, false)
}

/// Joins conditions, dropping the ones that change nothing. `neutral` is the constant
/// that doesn't affect the result, and what an empty list means.
fn combine(list: Vec<Tree>, neutral: bool) -> Tree {
    let mut kept = Vec::with_capacity(list.len());
    for tree in list {
        match &*tree {
            Node::Bool(value) if *value == neutral => {}
            Node::Bool(_) => return tree,
            // `a && b && c` is one flat list.
            Node::All(inner) if neutral => kept.extend(inner.iter().cloned()),
            Node::Any(inner) if !neutral => kept.extend(inner.iter().cloned()),
            _ => kept.push(tree),
        }
    }
    match kept.len() {
        0 => Arc::new(Node::Bool(neutral)),
        1 => kept.remove(0),
        _ if neutral => Arc::new(Node::All(kept)),
        _ => Arc::new(Node::Any(kept)),
    }
}
