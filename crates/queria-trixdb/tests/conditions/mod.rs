//! Random conditions, each as SQL and as a function in Rust. The tests of several adapters
//! include this file, and what is above it says which one.

use super::{Cond, Selected, TextFunctions as _, queries, table};

/// A small deterministic generator, so that a failure can be repeated.
pub struct Random(u64);

impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963);
        (self.0 >> 33) % limit
    }
}

type Row = (i64, Option<i64>, String);
/// SQL's three values: true, false and NULL.
type Eval = Box<dyn Fn(&Row) -> Option<bool>>;

fn compare(op: u64, a: Option<i64>, b: Option<i64>) -> Option<bool> {
    let (a, b) = (a?, b?);
    Some(match op {
        0 => a == b,
        1 => a != b,
        2 => a < b,
        3 => a <= b,
        4 => a > b,
        _ => a >= b,
    })
}

#[queries]
fn condition(r: &mut Random, t: Numbers, depth: u32) -> (Cond, Eval) {
    let kind = if depth == 0 { r.below(6) } else { r.below(10) };
    let n = r.below(5) as i64;
    let op = r.below(6);
    macro_rules! ops {
        ($a:expr, $b:expr) => {
            match op {
                0 => $a.eq($b),
                1 => $a.ne($b),
                2 => $a.lt($b),
                3 => $a.le($b),
                4 => $a.gt($b),
                _ => $a.ge($b),
            }
        };
    }
    match kind {
        0 => (ops!(t.a, n), Box::new(move |x| compare(op, Some(x.0), Some(n)))),
        1 => (ops!(t.b, n), Box::new(move |x| compare(op, x.1, Some(n)))),
        2 => (ops!((t.a + 1), t.b), Box::new(move |x| compare(op, Some(x.0 + 1), x.1))),
        3 => {
            let list: Vec<i64> = (0..r.below(6)).map(|_| r.below(5) as i64).collect();
            let sql = t.b.is_in(&list);
            // Nothing is in an empty list, not even NULL.
            let eval = move |x: &Row| match x.1 {
                _ if list.is_empty() => Some(false),
                b => b.map(|b| list.contains(&b)),
            };
            (sql, Box::new(eval))
        }
        4 => (t.b.is_distinct_from(n), Box::new(move |x| Some(x.1 != Some(n)))),
        5 => {
            let part = ["a", "%", "_", "'", "\\"][n as usize];
            (t.c.contains(part), Box::new(move |x| Some(x.2.contains(part))))
        }
        6 => {
            let (sql, eval) = condition(r, t, depth - 1);
            (!sql, Box::new(move |x| eval(x).map(|v| !v)))
        }
        _ => {
            let (left, l) = condition(r, t, depth - 1);
            let (right, e) = condition(r, t, depth - 1);
            if kind % 2 == 0 {
                (
                    left.and(right),
                    Box::new(move |x| match (l(x), e(x)) {
                        (Some(false), _) | (_, Some(false)) => Some(false),
                        (Some(true), Some(true)) => Some(true),
                        _ => None,
                    }),
                )
            } else {
                (
                    left.or(right),
                    Box::new(move |x| match (l(x), e(x)) {
                        (Some(true), _) | (_, Some(true)) => Some(true),
                        (Some(false), Some(false)) => Some(false),
                        _ => None,
                    }),
                )
            }
        }
    }
}

#[table("numbers")]
pub struct Number {
    #[key]
    pub id: i64,
    pub a: i64,
    pub b: Option<i64>,
    pub c: String,
}

/// The random numbers go on where the rows stopped.
pub fn rows() -> (Random, Vec<Number>) {
    let mut r = Random(7);
    let texts = ["a", "b%", "_", "it's", "\\", ""];
    let rows = (0..60)
        .map(|id| Number {
            id,
            a: r.below(5) as i64,
            b: (r.below(3) > 0).then(|| r.below(5) as i64),
            c: texts[r.below(6) as usize].to_owned(),
        })
        .collect();
    (r, rows)
}

/// A query, and the rows it should find.
pub fn round(r: &mut Random, rows: &[Number]) -> (Selected<i64>, Vec<i64>) {
    let mut eval = None;
    let query = numbers().order_by(|t| t.id).filter(|t| {
        let (sql, rust) = condition(r, t, 4);
        eval = Some(rust);
        sql
    });
    let eval = eval.expect("the filter ran");
    let expected =
        rows.iter().filter(|x| eval(&(x.a, x.b, x.c.clone())) == Some(true)).map(|x| x.id);
    (query.select(|t| t.id), expected.collect())
}
