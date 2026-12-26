use crate::node::Source;
use crate::render::Backend;
use crate::select::Select;
use crate::value::{Kind, Value};

/// What `#[table]` knows about a table.
#[derive(Debug)]
pub struct TableInfo {
    pub name: &'static str,
    pub columns: &'static [ColumnInfo],
}

#[derive(Debug)]
pub struct ColumnInfo {
    /// The name in the database.
    pub name: &'static str,
    /// The name in the struct.
    pub field: &'static str,
    pub kind: Kind,
    pub nullable: bool,
    pub key: bool,
    pub generated: bool,
    pub default: bool,
}

impl TableInfo {
    pub fn key(&self) -> impl Iterator<Item = &'static str> {
        self.columns.iter().filter(|c| c.key).map(|c| c.name)
    }

    /// The column whose value `insert!(...).id(db)` returns: the key if the database can make
    /// it, or else the first generated column. `#[table]` chooses its type the same way.
    pub fn generated(&self) -> Option<&'static ColumnInfo> {
        let key = self.columns.iter().find(|c| c.key && (c.generated || c.default));
        key.or_else(|| self.columns.iter().find(|c| c.generated))
    }
}

/// What a query lambda receives: a table's stand-in, or a tuple of them after a join.
pub trait Cols: Clone + Send + Sync + 'static {
    type Backend: Backend;
}

/// The stand-in of one table. `#[table]` implements it.
pub trait Table: Cols + Copy + Select<Self::Backend, Out = Self::Row> {
    /// The struct that holds a row.
    type Row: Send + 'static;
    /// The stand-in after a `left_join`, where every column may be NULL.
    type Null: Cols<Backend = Self::Backend> + Copy;
    /// The type of the key other tables refer to: the key column, or a tuple.
    type Key;
    /// The type of the column the database generates, or `()`.
    type Generated;

    const INFO: &'static TableInfo;

    #[doc(hidden)]
    fn at(source: Source) -> Self;
    #[doc(hidden)]
    fn null_at(source: Source) -> Self::Null;
    /// The values of the columns that aren't generated, in order.
    #[doc(hidden)]
    fn values(row: &Self::Row) -> Vec<Value>;
}

/// The struct that holds a row. `#[table]` implements it.
#[diagnostic::on_unimplemented(message = "`{Self}` is not a table; add `#[table(\"name\")]`")]
pub trait Row: Sized {
    type Table: Table<Row = Self>;
}
