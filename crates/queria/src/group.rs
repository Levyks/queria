use crate::expr::{Cond, Expr, IntoCond, Operand};
use crate::function::Function;
use crate::node::{Node, Tree};
use crate::table::Cols;
use crate::value::{Kind, Number, SqlType};

/// What a sum of `T` is: NULL if every value was.
pub type SumOf<T> = <T as SqlType>::Map<<T as Number>::Sum>;

/// The rows that share a key. Only the key and aggregates can be used.
#[derive(Clone, Copy)]
pub struct Group<K, C> {
    pub key: K,
    cols: C,
}

impl<K, C> Group<K, C> {
    pub(crate) fn new(key: K, cols: C) -> Self {
        Group { key, cols }
    }
}

impl<K: Clone + Send + Sync + 'static, C: Cols> Cols for Group<K, C> {
    type Backend = C::Backend;
}

/// Every row of a query, as one group. It may be empty, so all but counts can be NULL.
#[derive(Clone, Copy)]
pub struct Totals<C>(pub(crate) C);

impl<C: Cols> Cols for Totals<C> {
    type Backend = C::Backend;
}

fn aggregate<T, O: Operand>(function: Function, of: O) -> Expr<T, O::Backend> {
    Expr::call(function, O::Type::KIND, vec![of.to_tree()])
}

macro_rules! counts {
    ($self:ident => $cols:expr) => {
        /// The number of rows.
        pub fn count(&$self) -> Expr<i64, C::Backend> {
            Expr::of(Node::CountRows)
        }

        /// The number of rows for which a condition is true.
        pub fn count_where<R: IntoCond<C::Backend>>(
            &$self,
            f: impl FnOnce(C) -> R,
        ) -> Expr<i64, C::Backend> {
            let condition: Cond<C::Backend> = f($cols).into_cond();
            Expr::call(Function::CountWhere, Kind::Bool, vec![condition.tree])
        }

        /// The number of different values, not counting NULL.
        pub fn count_distinct<O: Operand<Backend = C::Backend>>(
            &$self,
            f: impl FnOnce(C) -> O,
        ) -> Expr<i64, C::Backend> {
            aggregate(Function::CountDistinct, f($cols))
        }
    };
}

impl<K, C: Cols> Group<K, C> {
    counts!(self => self.cols.clone());

    pub fn sum<O>(&self, f: impl FnOnce(C) -> O) -> Expr<SumOf<O::Type>, C::Backend>
    where
        O: Operand<Backend = C::Backend>,
        O::Type: Number,
    {
        aggregate(Function::Sum, f(self.cols.clone()))
    }

    pub fn avg<O>(&self, f: impl FnOnce(C) -> O) -> Expr<<O::Type as SqlType>::Map<f64>, C::Backend>
    where
        O: Operand<Backend = C::Backend>,
        O::Type: Number,
    {
        aggregate(Function::Average, f(self.cols.clone()))
    }

    pub fn min<O: Operand<Backend = C::Backend>>(
        &self,
        f: impl FnOnce(C) -> O,
    ) -> Expr<O::Type, C::Backend> {
        aggregate(Function::Min, f(self.cols.clone()))
    }

    pub fn max<O: Operand<Backend = C::Backend>>(
        &self,
        f: impl FnOnce(C) -> O,
    ) -> Expr<O::Type, C::Backend> {
        aggregate(Function::Max, f(self.cols.clone()))
    }
}

impl<C: Cols> Totals<C> {
    counts!(self => self.0.clone());

    pub fn sum<O>(
        &self,
        f: impl FnOnce(C) -> O,
    ) -> Expr<Option<<O::Type as Number>::Sum>, C::Backend>
    where
        O: Operand<Backend = C::Backend>,
        O::Type: Number,
    {
        aggregate(Function::Sum, f(self.0.clone()))
    }

    pub fn avg<O>(&self, f: impl FnOnce(C) -> O) -> Expr<Option<f64>, C::Backend>
    where
        O: Operand<Backend = C::Backend>,
        O::Type: Number,
    {
        aggregate(Function::Average, f(self.0.clone()))
    }

    pub fn min<O: Operand<Backend = C::Backend>>(
        &self,
        f: impl FnOnce(C) -> O,
    ) -> Expr<<O::Type as SqlType>::Null, C::Backend> {
        aggregate(Function::Min, f(self.0.clone()))
    }

    pub fn max<O: Operand<Backend = C::Backend>>(
        &self,
        f: impl FnOnce(C) -> O,
    ) -> Expr<<O::Type as SqlType>::Null, C::Backend> {
        aggregate(Function::Max, f(self.0.clone()))
    }
}

/// What `group_by` accepts: a column, an expression or a tuple of them.
#[diagnostic::on_unimplemented(message = "can't group by `{Self}`")]
pub trait GroupKey<B>: Clone + Send + Sync + 'static {
    #[doc(hidden)]
    fn keys(&self) -> Vec<Tree>;
}

impl<O: Operand + Send + Sync + 'static> GroupKey<O::Backend> for O {
    fn keys(&self) -> Vec<Tree> {
        vec![self.to_tree()]
    }
}

macro_rules! key_tuple {
    ($($name:ident $index:tt),*) => {
        impl<B, $($name: GroupKey<B>),*> GroupKey<B> for ($($name,)*) {
            fn keys(&self) -> Vec<Tree> {
                let mut all = Vec::new();
                $(all.extend(self.$index.keys());)*
                all
            }
        }
    };
}
key_tuple!(K0 0, K1 1);
key_tuple!(K0 0, K1 1, K2 2);
key_tuple!(K0 0, K1 1, K2 2, K3 3);
