# Tables and migrations

Your migrations are the only description of the schema. They are plain SQL, in the dialect of your database. Queria runs them, looks at what they made, and writes the structs.

## Generate the structs

```powershell
queria generate    # writes src/schema.rs
queria check       # fails if the file is out of date, for CI
```

This table

```sql
CREATE TABLE books (
    id INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    author_id INTEGER NOT NULL REFERENCES authors(id),
    year INTEGER,
    copies INTEGER NOT NULL DEFAULT 1
);
```

becomes this struct:

```rust,ignore
#[table("books")]
#[derive(Clone, Debug, PartialEq)]
pub struct Book {
    #[key]
    #[default]
    pub id: i64,
    pub title: String,
    #[belongs_to(Author)]
    pub author_id: i64,
    pub year: Option<i64>,
    #[default]
    pub copies: i64,
}
```

- `books()` is a query on the table, and `Book` is one row.
- A column that can be NULL is an `Option`.
- `#[default]` columns can be left out of an insert. `#[generated]` ones can't be written.
- `#[belongs_to(Author)]` gives you `book.author()` and `author.books()` in queries.

You can also write the structs by hand. Nothing else depends on the tool.

## Where the migrations run

The tool reads your `Cargo.toml` to find out which database you use:

| Your app uses | The migrations run on | Install with |
| --- | --- | --- |
| SQLite | SQLite, inside the program | `--features sqlite` |
| TrixDB | TrixDB, inside the program | |
| MySQL | TrixDB, with its own extensions turned off | |
| Postgres | a container of `postgres:18`, removed afterwards | `--features postgres` |
| SQL Server | the same with Microsoft's image for 2022, if you set `ACCEPT_EULA=Y` | `--features sqlserver` |
| Oracle | the same with `gvenzl/oracle-free:23-slim-faststart` | `--features oracle` |

You can choose another place:

```powershell
queria generate --docker mysql:8.4
queria generate --server postgres://me@localhost/postgres
queria generate --database library.db
```

- `--docker` uses a new container, and removes it afterwards. For MySQL, install with `--features mysql`.
- `--server` makes a new database on that server, and drops it afterwards. On Oracle it is a new user.
- `--database` doesn't run the migrations. It only reads the database as it is.

## Settings

Everything in `queria.toml` is optional:

```toml
migrations = "migrations"          # files named V1__name.sql
output = "src/schema.rs"
docker = "postgres:17"             # always use this container
tables = ["books", "loans"]        # only these
derive = ["serde::Serialize"]      # for every struct
not-null = ["free_books.id"]       # for a view that doesn't say so

[types]
"books.id" = "crate::BookId"       # your own type, also for columns that refer to it
"loans.state" = "crate::LoanState"
```

## Your own types

A wrapper keeps the ids of two tables apart. An enum without fields is stored as text:

```rust
#[derive(Clone, Copy, Debug, PartialEq, SqlType)]
pub struct BookId(pub i64);

#[derive(Clone, Copy, Debug, PartialEq, SqlEnum)]
#[sql(rename_all = "lowercase")]
pub enum Shelf {
    Front,
    Back,
    #[sql("in storage")]
    Storage,
}
```

| In Rust | Feature | On by default |
| --- | --- | --- |
| `bool`, integers, `f64`, `String`, `Vec<u8>` | | yes |
| dates and times of `jiff` | `jiff` | yes |
| dates and times of `chrono` | `chrono` | no |
| `uuid::Uuid` | `uuid` | yes |
| `rust_decimal::Decimal` | `decimal` | yes |
| `serde_json::Value`, `Json<YourType>` | `json` | yes |

The generated code names these crates, so add the ones it uses to your `Cargo.toml`, such as `cargo add jiff`.

## Migrate

The generated file lists the migrations, so a new one can't be forgotten:

```rust
db.migrate(MIGRATIONS)?;     // runs the ones this database doesn't have
db.check_schema(TABLES)?;    // optional: compares it with your structs
```

- Several programs can start at once. One does the work, and the others wait.
- Changing a file that already ran is an error. Add a new file instead.
- On SQLite, Postgres and SQL Server each file runs in a transaction, so one that fails leaves nothing behind. A statement that can't run in one, such as `VACUUM` or `CREATE INDEX CONCURRENTLY`, needs a file of its own that starts with the line `-- no-transaction`.
- MySQL, TrixDB and Oracle save each `CREATE` and `ALTER` at once. If a file stops halfway, the next start says so and doesn't go on until you repair it.
