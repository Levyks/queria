# MySQL

```rust,ignore
let db = Db::connect("mysql://me@localhost/library?pool_min=5&pool_max=20")?;
let books = books().filter(|b| b.copies > 0).to_vec(&db).await?;
```

Tested on version 8.4. MariaDB isn't supported. It connects when first used, and connections use UTC.

## Generating structs

By default, `queria generate` runs your migrations on TrixDB inside the program, with TrixDB's own extensions turned off. That needs no server. If MySQL accepts something that TrixDB doesn't, use MySQL itself:

```toml
docker = "mysql:8.4"
```

That needs `cargo install queria-cli --features mysql`.

## What works differently

- MySQL runs the assignments of an `update` from left to right. In `|b| [b.copies.set(0), b.year.set(b.copies)]`, the year becomes 0.
- It can't change a table that a subquery of the same statement reads.
- Text usually compares without regard to upper and lower case. That depends on the collation of the column.
- `id` returns the number of an `AUTO_INCREMENT` column. MySQL has no `returning`, so a key with another default can't be read back. Make it in your program.
- `CREATE` and `ALTER` can't be undone, so a migration that fails may leave part of its work.
