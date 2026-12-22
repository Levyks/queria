# Queria

LINQ-style typed queries for Rust, on [TrixDB](https://github.com/Levyks/trixdb) (sync) and
MySQL (async).

```rust
use queria_trixdb::prelude::*;

#[queries]
mod repo {
    use super::*;

    fn failed(c: Changes) -> Cond {
        c.state == ChangeState::Failed && c.attempts >= 3
    }

    pub fn search(db: &Db, model: Option<&str>, only_failed: bool) -> Result<Vec<MeterSummary>> {
        let mut found = meters().filter(|m| m.phases == 3 || m.box_id.is_null());
        if let Some(model) = model {
            found = found.filter(|m| m.model == model);
        }
        if only_failed {
            found = found.filter(|m| m.changes().any(failed));
        }
        found
            .order_by(|m| m.asset_no)
            .take(50)
            .select(|m| row!(MeterSummary {
                m.id,
                m.asset_no,
                street: m.r#box().street,
                failed: m.changes().filter(failed).count(),
            }))
            .to_vec(db)
    }
}
```

That sends one SQL statement. `MeterSummary` is a struct made from the `select`. A wrong column,
a wrong type or a function the database lacks doesn't compile. There is no change tracking and
no lazy loading: only methods that take `db` talk to the database.

## Tables come from SQL

Your migrations are the only description of the schema. `queria generate` runs them on a real
database, looks at the result and writes the structs:

```sql
-- migrations/V1__meters.sql
CREATE TABLE meters (
    id VARCHAR(32) PRIMARY KEY,
    model VARCHAR(20),
    phases BIGINT NOT NULL DEFAULT 1
);
```

```rust
// src/schema.rs
#[table("meters")]
#[derive(Clone, Debug, PartialEq)]
pub struct Meter {
    #[key]
    pub id: String,
    pub model: Option<String>,
    #[default]
    pub phases: i64,
}
```

Commit that file and run `queria check` in CI, which fails when it is out of date. The program is
only a tool; your app doesn't depend on it.

```sh
cargo install --path crates/queria-cli                    # TrixDB, inside the program
cargo install --path crates/queria-cli --features mysql   # and MySQL
queria generate
```

It finds out from `Cargo.toml` whether the app uses TrixDB or MySQL. For MySQL, TrixDB runs the
migrations with its own extensions turned off. If MySQL accepts something that TrixDB doesn't, or
you want the real thing, use a container, which is removed afterwards, or a server you have:

```sh
queria generate --docker mysql:8.4
queria generate --database mysql://user@localhost/meters   # only reads it
```

Everything in `queria.toml` is optional:

```toml
migrations = "migrations"          # files named V1__name.sql
output = "src/schema.rs"
docker = "mysql:8.4"               # always use a container
tables = ["meters", "changes"]     # only these
derive = ["serde::Serialize"]      # for every struct

[types]
"meters.id" = "crate::MeterId"     # your own type for a column and those that refer to it
```

The file also has `MIGRATIONS` and `TABLES`:

```rust
let db = Db::open("meters.trixdb")?;
db.migrate(schema::MIGRATIONS)?;     // runs the new ones; one program at a time
db.check_schema(schema::TABLES)?;    // optional: is this database what the code expects?
```

You can also write the structs by hand.

## Queries

| Runs the query | Gives |
|---|---|
| `.to_vec(db)` | every row |
| `.first(db)` | the first row, or `None` |
| `.one(db)` | the only row; none or several is an error |
| `.optional(db)` | the only row or `None`; several is an error |
| `.exists(db)`, `.count(db)` | `bool`, `i64` |
| `.max(db, \|c\| c.seq)`, `min`, `sum` | one value |
| `.each(db, \|row\| Ok(()))` | nothing; the rows aren't collected |

On MySQL, add `.await`.

```rust
meters()
    .left_join(changes(), |m, c| c.meter_id == m.id)
    .select(|(m, c)| (m.id, c.seq))                       // (String, Option<i64>)

changes()
    .group_by(|c| c.meter_id)
    .having(|g| g.count() > 1)
    .select(|g| row!(Busy { meter: g.key, total: g.count(), last: g.max(|c| c.seq) }))

meters().filter(|m| m.id.is_in(&ids))                     // an empty list finds nothing
meters().with_many(|m| m.changes()).to_vec(db)?           // Vec<(Meter, Vec<Change>)>, 2 statements
```

- **Conditions** are values. Return them from functions, build them in loops, and combine them with
  `&&`, `||`, `!`, `Cond::all(iter)` and `Cond::any(iter)`.
- **Queries** are values too. `found.clone().count(db)?` and `found.take(50).to_vec(db)?` share a filter.
- **NULL** works as in SQL: `m.box_id != "b1"` doesn't find rows without a box, and
  `m.box_id.is_distinct_from("b1")` does. Comparing with an `Option` doesn't compile, because it
  could mean "is NULL" or "skip this filter". Write `.is_null()` or `if let`.
- **`#[queries]`** goes on a module or function. It lets you write `==`, `<`, `&&` and so on in
  lambdas and in functions that return `Cond`. The column goes first: `m.phases == 3`. Without
  it, write `m.phases.eq(3)`.
- **`row!(Name { m.id, total: m.changes().count() })`** makes the struct `Name`. Using a name twice in one
  `#[queries]` module means the same struct. If the macro can't tell a field's type, the
  error asks for it: `total: i64 = ...`. Tuples and your own structs work as well.

### Functions

Columns have methods for text, numbers and dates, such as `to_lowercase`, `contains`, `start_of_day`,
`coalesce` and `abs`. Combine them in ordinary functions, or name any SQL function:

```rust
fn normalized(name: Expr<String>) -> Expr<String> {
    name.trim().to_lowercase()
}

sql_fn! {
    fn soundex(text: String) -> String = "SOUNDEX({0})";
}

meters().filter(|m| normalized(m.model.into()) == "x1" || soundex(m.model) == "X500")
```

## Writing

```rust
insert!(Change { meter_id, state: ChangeState::Pending }).run(db)?;          // or .id(db)
insert!(Change { meter_id: m, state: ChangeState::Pending } for m in list).run(db)?;
upsert!(Setting { name, body, updated: now, created: now } keep created).run(db)?;

changes()
    .filter(|c| c.seq == seq && c.state == ChangeState::Pending)
    .update_one(db, |c| [c.state.set(ChangeState::Sent), c.attempts.set(c.attempts + 1)])?;
changes().filter(|c| c.seq == seq).delete(db)?;
changes().everything().delete(db)?;
```

Leaving out a required column doesn't compile. `update` and `delete` need a filter or
`.everything()`. `update_one` returns whether it found the row, and changes nothing if it finds several.

## Transactions

```rust
db.write(|tx| {                              // MySQL: db.write(async |tx| { ... run(&tx).await })
    let next = changes().filter(|c| c.state == ChangeState::Pending).for_update().first(tx)?;
    tx.after_commit(|| notify());
    Ok(next)
})?;
db.read(|tx| { ... })?;                      // one snapshot; writes don't compile
```

`write` commits on `Ok` and rolls back on `Err`. After a conflict with another transaction it runs
the closure again, so side effects belong in `after_commit`. As in MySQL, two transactions can
read the same value and overwrite each other's change. Use `for_update()` on what you read, or
`db.serializable()`.

## Connections

`Db` is cheap to clone; share it freely. It reuses connections by itself:

| | TrixDB | MySQL |
|---|---|---|
| Calls | sync | async, on tokio |
| `Db` holds | the engine and up to 64 idle sessions | a pool of network connections |
| Limit | none: a call never waits for a session | 100 connections; then calls wait |
| Settings | none needed | `mysql://...?pool_min=5&pool_max=20` |

A pool made with `mysql_async` works too: `Db::new(pool)`. Connections keep their prepared
statements between calls. One that was cancelled midway, or ran something like `SET`, is reset or
thrown away before anyone else gets it.

## Raw SQL

```rust
let rows: Vec<Report> = sql("SELECT ... WHERE day >= ?").bind(start).to_vec(db)?;
```

`Report` derives `FromRow`. Nothing in the text is checked before it runs.

## Tests

```rust
#[queria_trixdb::test(schema::MIGRATIONS)]
fn claims_once(db: Db) { ... }               // its own database in memory
```

## Speed

One read by key with `.first(db)` takes 7.3 µs through Queria and 0.8 µs directly on the engine, without a
`LIMIT`. About 5 µs of the difference is because TrixDB is slower when the limit is a parameter, which
is to be fixed there. Writing the SQL text takes 0.7 µs. It isn't cached. The same query
always gives the same text, so the database can reuse its plan.
`cargo run --release -p queria-trixdb --example speed` measures it.

On MySQL the network decides: a read by key took 0.50 ms through Queria, and 0.48 ms with
`mysql_async` on one connection that had prepared it already.

## Limits

- `with_many` can be used once per query, without `take` inside it.
- Links need a key with one column.
- `filter` and `order_by` can't follow `take` or `skip`.
- MySQL runs the assignments of an `update` from left to right, and can't change a table that a
  subquery of the same statement reads.
- A table in another module needs its path: `#[belongs_to(crate::stock::Meter)]`.
- MariaDB and Postgres aren't supported.
- With `queria-trixdb`, your whole app gets `serde_json`'s features `arbitrary_precision` and `preserve_order`,
  because TrixDB turns them on. JSON objects then keep their order, and code that reads JSON numbers in
  its own way can fail. For `rust_decimal`, use `serde::arbitrary_precision` instead of `serde::float`.

## Working on it

```sh
python fetch-deps.py    # TrixDB and its wire libraries, into .deps
cargo test --workspace --features queria-cli/mysql
```

The MySQL tests use TrixDB's MySQL server. To use a real one, set `QUERIA_MYSQL_URL`; the tests make and
drop their own databases. `cargo test -p queria-cli --features mysql -- --ignored` needs Docker.

| Crate | Contents |
|---|---|
| `queria` | Queries, writes and the SQL writer, without a database |
| `queria-macros` | `#[table]`, `#[queries]`, `row!`, `insert!` and the rest |
| `queria-mysql-dialect` | What TrixDB and MySQL share: functions, migrations, reading a schema |
| `queria-trixdb`, `queria-mysql` | The adapters that apps use |
| `queria-cli` | `queria generate` and `queria check` |
