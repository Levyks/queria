//! The macros of `queria`. They only see the code they are written on: no database, no
//! files except `Cargo.toml`, to find out which adapter the crate uses.

mod adapter;
mod derive;
mod insert;
mod queries;
mod row;
mod sql_fn;
mod table;
mod test;

use proc_macro::TokenStream;

fn output(result: syn::Result<proc_macro2::TokenStream>) -> TokenStream {
    result.unwrap_or_else(|e| e.to_compile_error()).into()
}

/// Describes a table and the struct that holds one row.
///
/// ```ignore
/// #[table("changes")]
/// struct Change {
///     #[key] #[generated] seq: i64,
///     #[belongs_to(Meter)] meter_id: String,
///     #[default] attempts: i64,
///     #[column("async")] is_async: bool,
/// }
/// ```
///
/// This makes the function `changes()`, the stand-in `Changes`, and the links
/// `change.meter()` and `meter.changes()`. Rename the first two with
/// `#[table("changes", cols = MeterChanges)]`, and the links with
/// `#[belongs_to(Meter, one = owner, many = owned_changes)]`.
#[proc_macro_attribute]
pub fn table(args: TokenStream, input: TokenStream) -> TokenStream {
    output(table::expand(args.into(), input.into()))
}

/// Lets query lambdas use `==`, `<`, `&&` and the other operators, and expands `row!`.
/// Goes on a module, a function or an `impl`.
///
/// Operators are changed inside closures passed to query methods, and in functions that
/// return `Cond`. For ordinary values they keep their meaning.
#[proc_macro_attribute]
pub fn queries(args: TokenStream, input: TokenStream) -> TokenStream {
    let _ = args;
    output(queries::expand(input.into()))
}

/// Builds a struct from a `select`. Only works inside `#[queries]`.
///
/// `row! { m.id }` makes an unnamed struct, and `row!(Summary { m.id, n: i64 = ... })` a
/// public one.
#[proc_macro]
pub fn row(_: TokenStream) -> TokenStream {
    let message = "use `row!` directly in a `select`, in a module or function with `#[queries]`";
    output(Err(syn::Error::new(proc_macro2::Span::call_site(), message)))
}

/// Inserts rows: `insert!(Change { meter_id, state: Pending }).run(db)`, or
/// `insert!(Change { meter_id: x.meter } for x in list).run(db)`.
///
/// `meter_id` alone is short for `meter_id: meter_id`. A value can be a reference, so there is no
/// need to clone it. Leaving out a required column doesn't compile.
#[proc_macro]
pub fn insert(input: TokenStream) -> TokenStream {
    output(insert::expand(input.into(), false))
}

/// Inserts rows, or overwrites the ones whose key exists:
/// `upsert!(Setting { name, body, created: now } keep created).run(db)`.
///
/// The columns after `keep` are only written the first time.
#[proc_macro]
pub fn upsert(input: TokenStream) -> TokenStream {
    output(insert::expand(input.into(), true))
}

/// Lists what an update changes: `users().filter(...).update(db, |u| set!(u { name: &name, admin }))`.
///
/// `admin` alone is short for `admin: admin`. A value can be a reference, or computed from the
/// row: `attempts: u.attempts + 1`.
#[proc_macro]
pub fn set(input: TokenStream) -> TokenStream {
    output(insert::assignments(input.into()))
}

/// Makes SQL functions callable in queries:
/// `sql_fn! { pub fn levenshtein(a: String, b: String) -> i64 = "LEVENSHTEIN({0}, {1})"; }`
///
/// The text is not checked.
#[proc_macro]
pub fn sql_fn(input: TokenStream) -> TokenStream {
    output(sql_fn::expand(input.into()))
}

/// Stores an enum without fields as text.
///
/// The text is the variant's name. Change all of them with
/// `#[sql(rename_all = "snake_case")]`, or `"SCREAMING_SNAKE_CASE"`, `"kebab-case"`,
/// `"lowercase"`, `"UPPERCASE"`, `"camelCase"`; and one with `#[sql("text")]`.
///
/// For an enum of the database, as Postgres has, name it: `#[sql(type = "change_state")]`.
#[proc_macro_derive(SqlEnum, attributes(sql))]
pub fn sql_enum(input: TokenStream) -> TokenStream {
    output(derive::sql_enum(input.into()))
}

/// Stores a wrapper such as `struct MeterId(String)` like the type inside it.
///
/// `#[sql(type = "citext")]` says which type of the database it is for, where that isn't the
/// usual one for the type inside.
#[proc_macro_derive(SqlType, attributes(sql))]
pub fn sql_type(input: TokenStream) -> TokenStream {
    output(derive::sql_type(input.into()))
}

/// Reads a struct from handwritten SQL, matching columns to fields by name.
#[proc_macro_derive(FromRow, attributes(column))]
pub fn from_row(input: TokenStream) -> TokenStream {
    output(derive::from_row(input.into()))
}

/// Gives a test its own database: `#[test] fn works(db: Db) { ... }`. With
/// `#[test(crate::MIGRATIONS)]`, the migrations have been applied.
///
/// On TrixDB it is in memory. The migrations run once, and every test gets a copy.
///
/// On Postgres the test is an `async fn`. The database is a new one on the server of the
/// variable `QUERIA_POSTGRES_URL`, whose user must be allowed to create databases, and it is
/// dropped afterwards. MySQL doesn't have this.
#[proc_macro_attribute]
pub fn test(args: TokenStream, input: TokenStream) -> TokenStream {
    output(test::expand(args.into(), input.into()))
}
