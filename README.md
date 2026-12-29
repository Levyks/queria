# Queria

LINQ-style typed queries for Rust, on SQLite and [TrixDB](https://github.com/Levyks/trixdb) (sync),
Postgres, MySQL, SQL Server and Oracle (async). Oracle is experimental.

**[Website](https://levyks.github.io/queria/)** · [Your first queries](https://github.com/Levyks/queria/blob/main/docs/getting-started.md) · [Guides](#guides)

```rust
#[queries]
fn search(db: &Db, title: Option<&str>, only_free: bool) -> Result<Vec<Found>> {
    let mut found = books().filter(|b| b.year >= 1900 || b.year.is_null());
    if let Some(title) = title {
        found = found.filter(|b| b.title.contains(title));
    }
    if only_free {
        found = found.filter(|b| !b.loans().any(|l| l.state == LoanState::Out));
    }
    found
        .order_by(|b| b.title)
        .take(50)
        .select(|b| row!(Found {
            b.title,
            author: b.author().name,
            out: b.loans().filter(|l| l.state == LoanState::Out).count(),
        }))
        .to_vec(db)
}
```

That sends one SQL statement. `Found` is a struct made from the `select`.

It is inspired by LINQ and Entity Framework Core. If you know those, start with
[Coming from EF Core](https://github.com/Levyks/queria/blob/main/docs/from-ef-core.md).

- **Checked by the compiler.** A wrong column, a wrong type, a missing required field or a function that the
  database lacks doesn't compile.
- **Your schema stays SQL.** Write migrations, and `queria generate` writes the structs.
- **Nothing hidden.** There is no change tracking and no lazy loading. Only methods that take `db` talk to the
  database, and every query can show its SQL.

## Install

```sh
cargo add queria-sqlite   # or -trixdb, -postgres, -mysql, -sqlserver or -oracle
```

Add only the adapter. It has everything an app needs. The tool that writes the structs is separate:

```sh
cargo install queria-cli                     # for TrixDB and MySQL
cargo install queria-cli --features sqlite   # or postgres, sqlserver, oracle
queria generate
```

## Writing

```rust
let id = insert!(Author { name: &name, country: "Brazil" }).id(db)?;
insert!(Book { title, author_id: id } for title in &titles).run(db)?;       // all or none

db.write(|tx| {
    let lent = loans().filter(|l| l.id == id).for_update().one(tx)?;
    loans()
        .filter(|l| l.id == lent.id)
        .update(tx, |l| set!(l { due: l.due.add_days(14), renewals: l.renewals + 1 }))?;
    Ok(())
})?;
```

An update or delete without a filter is an error, unless you say `.everything()`.

## Guides

| | |
|---|---|
| [Your first queries](https://github.com/Levyks/queria/blob/main/docs/getting-started.md) | From an empty project to a joined query |
| [Coming from EF Core](https://github.com/Levyks/queria/blob/main/docs/from-ef-core.md) | The same names side by side, and what works differently |
| [Tables and migrations](https://github.com/Levyks/queria/blob/main/docs/tables.md) | `queria generate`, its settings, and your own types |
| [Queries](https://github.com/Levyks/queria/blob/main/docs/queries.md) | Filters, links, joins, groups and results |
| [Insert, update and delete](https://github.com/Levyks/queria/blob/main/docs/writing.md) | Also upserts, `set!` and `returning` |
| [Transactions](https://github.com/Levyks/queria/blob/main/docs/transactions.md) | What runs again, locks, and errors |
| [Functions and raw SQL](https://github.com/Levyks/queria/blob/main/docs/functions.md) | What the database computes, and your own functions |
| [Tests](https://github.com/Levyks/queria/blob/main/docs/testing.md) | A database for each test |
| [How the databases differ](https://github.com/Levyks/queria/blob/main/docs/databases.md) | And a page each for [SQLite](https://github.com/Levyks/queria/blob/main/docs/sqlite.md), [TrixDB](https://github.com/Levyks/queria/blob/main/docs/trixdb.md), [Postgres](https://github.com/Levyks/queria/blob/main/docs/postgres.md), [MySQL](https://github.com/Levyks/queria/blob/main/docs/mysql.md), [SQL Server](https://github.com/Levyks/queria/blob/main/docs/sqlserver.md) and [Oracle](https://github.com/Levyks/queria/blob/main/docs/oracle.md) |
| [Known limits](https://github.com/Levyks/queria/blob/main/docs/limits.md) | What it can't do |

## Speed

On SQLite, compared with prepared statements through `rusqlite` written by hand
(`cargo run --release -p queria-sqlite --example sqlite_speed`):

| | By hand | Queria |
|---|---|---|
| One row by key, in a file | 2.2 µs | 3.1 µs |
| The same, inside a transaction | 0.4 µs | 1.3 µs |
| 10 000 rows | 1.3 ms | 2.0 ms |
| Insert one, in a file | 8.6 µs | 9.4 µs |
| Insert 10 000 | 4.5 ms | 4.4 ms |

On TrixDB, a read by key takes 2.0 µs through Queria and 0.8 µs directly on the engine. On MySQL it took 0.50 ms,
and 0.48 ms with `mysql_async` on one connection that had prepared it already.

## Working on it

```sh
docker run -d -e POSTGRES_HOST_AUTH_METHOD=trust -p 127.0.0.1:5432:5432 postgres
export QUERIA_POSTGRES_URL=postgres://postgres@127.0.0.1/postgres
cargo test --workspace --exclude queria-sqlserver --exclude queria-oracle --exclude oracle-rs-queria \
    --features queria-cli/mysql,queria-cli/postgres,queria-cli/sqlite
```

The tests make and drop their own databases. The MySQL tests use TrixDB's MySQL server, or a real one in
`QUERIA_MYSQL_URL`. With servers in `QUERIA_SQLSERVER_URL` and `QUERIA_ORACLE_URL` as well,
`cargo test --workspace --all-features` runs everything. `cargo test -p queria-cli --all-features -- --ignored`
needs Docker.
The tests also compile the samples in this file and in `docs`, and compare the SQL on the website.

`python publish.py` checks that every crate can be published. [`site`](https://github.com/Levyks/queria/tree/main/site) is the website.

| Crate | Contents |
|---|---|
| `queria` | Queries, writes, the SQL writer and transactions, without a database |
| `queria-macros` | `#[table]`, `#[queries]`, `row!`, `insert!`, `set!` and the rest |
| `queria-mysql-dialect` | What TrixDB and MySQL share: functions, running migrations, reading a schema |
| `queria-sqlite`, `queria-trixdb`, `queria-postgres`, `queria-mysql`, `queria-sqlserver`, `queria-oracle` | The adapters that apps use |
| `oracle-rs-queria` | The driver of `queria-oracle`, made from [`oracle-rs`](https://github.com/stiang/oracle-rs) |
| `queria-cli` | `queria generate` and `queria check` |
