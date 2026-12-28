# SQLite

```rust
let db = Db::open("library.db")?;       // makes the file if needed
let other = Db::in_memory()?;           // gone with its last handle
```

SQLite 3.55 is compiled into your program. To use the system's, version 3.46 or later, turn the feature `bundled` off.

## Settings

A file is opened with a write-ahead log and with foreign keys checked. A call waits up to five seconds for other programs that write to it. A power cut can undo the last few transactions, but never damages the file.

`open_with` runs for every connection, so your own settings go there:

```rust
let db = Db::open_with("library.db", |c| {
    c.execute_batch("PRAGMA synchronous = FULL")
})?;
```

`c` is a connection of `rusqlite`, which is `queria_sqlite::rusqlite` too. With its feature `functions`, you can add SQL functions written in Rust there, and name them with `sql_fn!`.

## One writes, many read

In a file, any number of threads can read while one writes. In memory there is a single connection, so calls wait for each other.

A thread that would wait for itself gets an error instead of hanging. The usual mistake is `db` where `tx` belongs, inside `db.write`.

## What it adds

- `returning`, and `.on(…)` for upserts. See [Writing](writing.md#return-what-was-written).
- `contains_ignore_case`, `starts_with_ignore_case`, `eq_ignore_case` and `glob` for text. SQLite only knows upper and lower case for the letters A to Z.
- `full_text`, for searching in a virtual table made with FTS5: `notes().filter(|n| n.body.full_text("rust AND quer*"))`.
- `get`, `get_text` and `has_key` on JSON.

## How values are kept

SQLite only has numbers, text and bytes. Queria keeps the other types in one form, which sorts and compares correctly:

| In Rust | In the database |
| --- | --- |
| dates and times | text such as `2026-03-05 10:30:15.25`, in UTC, as `CURRENT_TIMESTAMP` gives |
| `uuid::Uuid` | text such as `67e55044-10b1-426f-9247-bb680e5fe0c8` |
| `Decimal` | a floating point number. More than 15 digits is an error |
| `bool` | 0 or 1 |

Rows that another program wrote in a different form can be read, but don't compare correctly.

In a column declared as `JSON`, a document that is only a number becomes SQLite's own kind of number: `1.0` turns into `1`, and more than 19 digits are rounded.

## Generating structs

`queria generate` goes by the type that a column was declared with. `DATETIME`, `BOOLEAN`, `DECIMAL(12, 3)`, `UUID` and `JSON` mean what they say. A column without a type, such as a computed one of a view, needs one under `[types]`.

## Changing a table

SQLite can't change most of a column, so you replace the table: make a new one, copy the rows, drop the old one, and rename. Do that in one migration. Foreign keys are checked at its end, not on the way.

While a `-- no-transaction` file runs, a lock file next to the database makes other programs wait.
