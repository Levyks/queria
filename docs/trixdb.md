# TrixDB

[TrixDB](https://github.com/Levyks/trixdb) is a database written in Rust that runs inside your program and speaks the SQL of MySQL.

```rust,ignore
let db = Db::open("library.trixdb")?;    // or Db::in_memory()
let books = books().filter(|b| b.copies > 0).to_vec(&db)?;
```

Calls return their result, without `.await`. Several transactions can write at the same time. When two change the same rows, `db.write` runs one of them again.

## Settings

There is nothing to configure. If you open the database yourself, `Db::new(database)` takes it, and `db.database()` gives it back.

`db.strict_mysql()` turns off what TrixDB accepts beyond MySQL. Use it in tests of an app that also runs on MySQL.

## What works differently

- `CREATE` and `ALTER` can't be undone, as on MySQL, so a migration that fails may leave part of its work.
- There is no `returning`. `id` returns the number of an `AUTO_INCREMENT` column.
