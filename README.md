# Queria

LINQ-style typed queries for Rust, on SQLite and [TrixDB](https://github.com/Levyks/trixdb) (sync),
Postgres and MySQL (async).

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

## Install

```sh
cargo add queria-sqlite   # or queria-trixdb, queria-postgres or queria-mysql
```

Add only the adapter. It has everything an app needs, including the types from `queria`.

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
cargo install queria-cli                                    # TrixDB and MySQL
cargo install queria-cli --features sqlite,postgres,mysql   # and the others
queria generate
```

It finds out from `Cargo.toml` which database the app uses, and runs the migrations there:

| | Runs them on |
|---|---|
| SQLite | SQLite, inside the program |
| TrixDB | TrixDB, inside the program |
| Postgres | a container of `postgres:18`, removed afterwards |
| MySQL | TrixDB, with its own extensions turned off |

If MySQL accepts something that TrixDB doesn't, or you want another version or your own server, say so:

```sh
queria generate --docker mysql:8.4
queria generate --server postgres://me@localhost/postgres     # in a new database, dropped afterwards
queria generate --database postgres://me@localhost/meters     # runs nothing, only reads this one
queria generate --database meters.db                          # the same for a file of SQLite
```

Everything in `queria.toml` is optional:

```toml
migrations = "migrations"          # files named V1__name.sql
output = "src/schema.rs"
docker = "postgres:17"             # always use this container
tables = ["meters", "changes"]     # only these
derive = ["serde::Serialize"]      # for every struct
not-null = ["active_meters.id"]    # for views: Postgres doesn't say which columns can be NULL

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

On Postgres and MySQL, add `.await`.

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
insert!(Change { meter_id: m, state: ChangeState::Pending } for m in list).run(db)?;     // all or none
upsert!(Setting { name, body, updated: now, created: now } keep created).run(db)?;

changes()
    .filter(|c| c.seq == seq && c.state == ChangeState::Pending)
    .update_one(db, |c| [c.state.set(ChangeState::Sent), c.attempts.set(c.attempts + 1)])?;
changes().filter(|c| c.seq == seq).delete(db)?;
changes().everything().delete(db)?;
```

Leaving out a required column doesn't compile. `update` and `delete` need a filter or
`.everything()`. `update_one` returns whether it found the row, and changes nothing if it finds several.

### Seeing the SQL

These need no database, and give what running it would send:

```rust
let statement = found.to_sql()?;                          // also count_sql, exists_sql
let statement = old.update_sql(|c| [c.attempts.set(0)])?; // also delete_sql
let statements = insert!(...).to_sql()?;                  // also upsert!; a long list can need several
println!("{statement}");
```

```text
UPDATE "changes" AS t1 SET "attempts" = $1 WHERE t1."seq" < $2
-- Int(0), Int(100)
```

`statement.sql` and `statement.params` have the parts. An update or delete without a filter is an error
here too.

## Transactions

```rust
db.write(|tx| {                              // async: db.write(async |tx| { ... run(&tx).await })
    let next = changes().filter(|c| c.state == ChangeState::Pending).for_update().first(tx)?;
    tx.after_commit(|| notify());
    Ok(next)
})?;
db.read(|tx| { ... })?;                      // one snapshot; writes don't compile

let tx = db.begin()?;                        // by hand, when it doesn't fit in a closure
insert!(...).run(&tx)?;
tx.commit()?;                                // dropping it undoes it
```

`write` commits on `Ok` and rolls back on `Err`. After a conflict with another transaction it runs the
closure again, which `begin` can't, so prefer `write`, and put side effects in `after_commit`.

If a call is cancelled, for example by a timeout, its transaction can't go on or be saved.

Two transactions can read the same value and overwrite each other's change. Use `for_update()` on what
you read, or `db.serializable()`.

## Connections

`Db` is cheap to clone; share it freely. It reuses connections by itself:

| | SQLite | TrixDB | Postgres | MySQL |
|---|---|---|---|---|
| Calls | sync | sync | async, on tokio | async, on tokio |
| `Db` holds | one connection that writes, and up to 16 idle ones that read | the engine and up to 64 idle sessions | a pool of connections | a pool of connections |
| Limit | one writes at a time; reading never waits | none: a call never waits | 20 connections; then calls wait | 100 connections; then calls wait |
| Settings | `Db::open_with(path, \|c\| ...)` | none needed | `postgres://...?pool_max=50` | `mysql://...?pool_min=5&pool_max=20` |

Connections keep their prepared statements between calls. One that was cancelled midway, or ran
something like `SET`, is reset or thrown away before anyone else gets it. On Postgres that includes
`SELECT set_config(...)` and `pg_advisory_lock(...)`, but not a function of yours that calls them. For what this library
doesn't cover, there is `db.with_connection(|c| ...)` on SQLite, `db.session()` on TrixDB, `db.client()` on Postgres and `db.pool()` on MySQL.

## SQLite

```rust
use queria_sqlite::prelude::*;

let db = Db::open("meters.db")?;             // or Db::in_memory()
db.migrate(schema::MIGRATIONS)?;
insert!(Meter { id: "m1", model: "X500" }).run(&db)?;
```

SQLite 3.55 is compiled into the program. To use the system's, version 3.46 or later, turn the feature `bundled`
off. A file is opened with a write-ahead log and with foreign keys checked, and a call waits up to five
seconds for other programs that write to it. The log means that a power cut can undo the last few transactions,
but never damages the file. Your own settings go in `open_with`, which runs for every connection:

```rust
let db = Db::open_with("meters.db", |c| c.execute_batch("PRAGMA synchronous = FULL"))?;
```

`c` is a connection of [`rusqlite`](https://docs.rs/rusqlite), which is `queria_sqlite::rusqlite` too. With its
feature `functions`, you can add SQL functions written in Rust there, and name them with `sql_fn!`.

- **Reading and writing** at the same time is fine in a file: `Db` has a connection for each. In memory there is a
  single connection, so calls wait for each other. If a thread would wait for itself, such as by using `db`
  instead of `tx` inside `db.write`, that is an error.
- **`returning`** and `.on(...)` work as on Postgres.
- **Text** has `contains_ignore_case`, `starts_with_ignore_case`, `eq_ignore_case` and `glob`. `contains` tells upper
  from lower case. SQLite only knows the case of the letters A to Z.
- **Searching** in a virtual table made with FTS5: `notes().filter(|n| n.body.full_text("rust AND quer*"))`.
- **JSON** columns have `get`, `get_text` and `has_key`. In a column declared as `JSON`, SQLite keeps a document that is only a
  number as its own kind of number: `1.0` becomes `1`, and more than 19 digits are rounded.

SQLite only has numbers, text and bytes, so Queria keeps the other types in one form, which sorts and
compares correctly. Rows that another program wrote in a different form are read, but don't compare correctly:

| Rust | In the database |
|---|---|
| `jiff::Timestamp` and dates | text: `2026-03-05 10:30:15.25`, in UTC, as `CURRENT_TIMESTAMP` gives |
| `uuid::Uuid` | text: `67e55044-10b1-426f-9247-bb680e5fe0c8` |
| `Decimal` | a floating point number; more than 15 digits is an error |
| `bool` | 0 or 1 |

`queria generate` goes by the type that a column was declared with: `DATETIME`, `BOOLEAN`, `DECIMAL(12, 3)`, `UUID` and
`JSON` mean what they say. For a column without one, such as a computed one of a view, give it a type under
`[types]`. Each migration runs in a transaction and foreign keys are checked at its end, so it can replace a
table, which is how SQLite changes a column. `VACUUM` needs a file of its own that starts with
the line `-- no-transaction`. While it runs, a lock file next to the database makes other programs wait.

## Postgres

```rust
use queria_postgres::prelude::*;

#[queries]
async fn claim(db: &Db, count: u64) -> Result<Vec<Job>> {
    jobs()
        .filter(|j| j.state == JobState::Ready && j.tags.has("export"))
        .order_by(|j| j.id)
        .take(count)
        .returning(|j| j)                            // the rows as they are afterwards
        .update(db, |j| [j.state.set(JobState::Running)])
        .await
}
```

Tested on versions 13 and 18. What it has beyond the other databases:

- **`returning`** on `insert!`, `update` and `delete`, in the same statement:
  `insert!(Job { .. }).returning(|j| (j.id, j.made)).one(db)`.
- **Enums** made with `CREATE TYPE` become Rust enums, one for each type.
- **Arrays** are `Vec<T>`: `tags.has("x")`, `tags.has_any(["x", "y"])`, `has_all`, `item_count`.
- **JSON** is `serde_json::Value`, or a type of yours with `"jobs.options" = "Json<crate::Options>"` under
  `[types]`: `options.get_text("level")`, `get`, `contains_json`, `has_key`.
- **Text** has `contains_ignore_case`, `starts_with_ignore_case`, `eq_ignore_case` and `matches` for
  regular expressions. Postgres tells upper from lower case, where MySQL usually doesn't.
- **Other types**: `#[derive(SqlType)] #[sql(type = "inet")] struct Address(String);`

What works differently:

- An upsert looks at the primary key. For other unique columns, name them:
  `upsert!(...).on(|j| (j.code, j.region)).run(db)`.
- After a statement fails, Postgres accepts nothing more in that transaction, and `write` returns an error even if
  the closure goes on. Put a part that may fail in `tx.nested(async |tx| ...)`. While it runs, only the
  `tx` that its closure gets works.
- `for_update` locks the rows of the first table and of a `join`, not the ones that a `left_join` or a link adds:
  Postgres can't lock those.
- Each migration runs in a transaction, so one that fails leaves nothing behind, and several programs may
  start at once. A statement that can't run in one, such as `CREATE INDEX CONCURRENTLY`, needs a file of its
  own that starts with the line `-- no-transaction`.
- Encrypted connections always check the server's certificate. For one of your own, use
  `?sslmode=require&sslrootcert=ca.pem`.

## Raw SQL

```rust
let rows: Vec<Report> = sql("SELECT ... WHERE day >= ?").bind(start).to_vec(db)?;     // Postgres: $1
```

`Report` derives `FromRow`. Nothing in the text is checked before it runs.

## Tests

```rust
#[queria_sqlite::test(schema::MIGRATIONS)]   // or queria_trixdb
fn claims_once(db: Db) { ... }               // its own database in memory

#[queria_postgres::test(schema::MIGRATIONS)]
async fn claims_once(db: Db) { ... }         // its own database on the server in QUERIA_POSTGRES_URL
```

## Speed

One read by key takes 2.0 µs through Queria and 0.8 µs directly on the engine. Writing the SQL text takes
0.7 µs of that. It isn't cached. The same query always gives the same text, so the database can
reuse its plan. `cargo run --release -p queria-trixdb --example speed` measures it.

On SQLite, compared with prepared statements through `rusqlite` written by hand
(`cargo run --release -p queria-sqlite --example sqlite_speed`):

| | By hand | Queria |
|---|---|---|
| One row by key, in a file | 2.2 µs | 3.1 µs |
| The same, inside a transaction | 0.4 µs | 1.3 µs |
| 10 000 rows | 1.3 ms | 2.0 ms |
| Insert one, in a file | 8.6 µs | 9.4 µs |
| Insert 10 000 | 4.5 ms | 4.4 ms |

On Postgres and MySQL the network decides, so what counts is how often a call waits for the server. On
Postgres a read or a write by itself waits once, and a transaction once for each call and once for the
commit: `BEGIN` and savepoints travel with the next statement. Many rows are sent at once, without
waiting in between. A list of any length is one parameter, so `is_in` always uses the same
prepared statement.

On MySQL, a read by key took 0.50 ms through Queria, and 0.48 ms with
`mysql_async` on one connection that had prepared it already.

## Limits

- `with_many` can be used once per query, without `take` inside it.
- Links need a key with one column.
- `filter` and `order_by` can't follow `take` or `skip`.
- MySQL runs the assignments of an `update` from left to right, and can't change a table that a
  subquery of the same statement reads.
- A list in `is_in` can have 32,766 values on SQLite and 65,535 on MySQL, less the other values of the query. SQLite also
  refuses more than 1,000 conditions in one `Cond::any`.
- A table in another module needs its path: `#[belongs_to(crate::stock::Meter)]`.
- MariaDB isn't supported.
- Inside `db.write` on Postgres, the two statements of `with_many` can see different moments. In `db.read`,
  and used directly, they see the same one.

## Working on it

```sh
docker run -d -e POSTGRES_HOST_AUTH_METHOD=trust -p 127.0.0.1:5432:5432 postgres
export QUERIA_POSTGRES_URL=postgres://postgres@127.0.0.1/postgres
cargo test --workspace --features queria-cli/mysql,queria-cli/postgres,queria-cli/sqlite
```

The tests make and drop their own databases. The MySQL tests use TrixDB's MySQL server, or a real one in
`QUERIA_MYSQL_URL`. `cargo test -p queria-cli --features mysql,postgres -- --ignored` needs Docker.

`python publish.py` checks that every crate can be published.

| Crate | Contents |
|---|---|
| `queria` | Queries, writes, the SQL writer and transactions, without a database |
| `queria-macros` | `#[table]`, `#[queries]`, `row!`, `insert!` and the rest |
| `queria-mysql-dialect` | What TrixDB and MySQL share: functions, running migrations, reading a schema |
| `queria-sqlite`, `queria-trixdb`, `queria-postgres`, `queria-mysql` | The adapters that apps use |
| `queria-cli` | `queria generate` and `queria check` |
