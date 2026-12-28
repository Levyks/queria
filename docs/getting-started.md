# Your first queries

Make a small library in SQLite, put a book in it, and ask for it back. The other databases work the same way: only the crate changes, and Postgres and MySQL need `.await`.

## Create a project

```powershell
cargo new library
cd library
cargo add queria-sqlite
cargo install queria-cli --features sqlite
```

`queria-sqlite` is the only Queria crate that your program needs. SQLite itself is compiled in. `queria-cli` is a tool for you, not a dependency.

## Describe the tables in SQL

Put this in `migrations/V1__library.sql`:

```sql
CREATE TABLE authors (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    country TEXT
);

CREATE TABLE books (
    id INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    author_id INTEGER NOT NULL REFERENCES authors(id),
    year INTEGER,
    copies INTEGER NOT NULL DEFAULT 1
);
```

Then let Queria write the structs:

```powershell
queria generate
```

It ran your SQL on a real SQLite database, looked at the result, and wrote `src/schema.rs`. Commit that file. [Tables and migrations](tables.md) has the rest.

## Write and read

Replace `src/main.rs`:

```rust,ignore
use queria_sqlite::prelude::*;

mod schema;
use schema::*;

#[queries]
fn main() -> Result<()> {
    let db = Db::open("library.db")?;
    db.migrate(MIGRATIONS)?;
    db.check_schema(TABLES)?;

    let name = "Clarice Lispector";
    let author_id = insert!(Author { name, country: "Brazil" }).id(&db)?;
    insert!(Book { title: "The Hour of the Star", author_id, year: 1977 }).run(&db)?;

    let found = books()
        .filter(|b| b.author().country == "Brazil" && b.year >= 1900)
        .order_by(|b| b.title)
        .select(|b| row!(Found { b.title, author: b.author().name }))
        .to_vec(&db)?;
    for book in found {
        println!("{} by {}", book.title, book.author);
    }
    Ok(())
}
```

```text
The Hour of the Star by Clarice Lispector
```

What happened there:

- `migrate` made the tables, and does nothing the next time. `check_schema` compares them with your structs.
- `insert!` doesn't compile if you leave out a column that the table needs. `id` returns the key that SQLite made.
- `#[queries]` is what lets you write `==`, `>=` and `&&` in a filter. The filter becomes SQL. It doesn't run in Rust.
- `b.author()` follows the foreign key. It adds a join to the same statement, and never sends another query.
- `row!` makes the struct `Found` from what you selected, so you never write a struct for each query.
- Only `to_vec(&db)`, and methods like it that take `db`, talk to the database.

## See the SQL

Any query can tell what it would send, without a database:

```rust
let statement = books().filter(|b| b.copies == 0).to_sql()?;
println!("{statement}");
```

## Next

[Queries](queries.md) covers filters, joins, groups and links. [Writing](writing.md) has inserts, updates and deletes, and [Transactions](transactions.md) makes several calls one. If you haven't chosen a database, see [how they differ](databases.md).
