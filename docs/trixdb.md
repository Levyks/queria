# TrixDB

[TrixDB](https://github.com/Levyks/trixdb) runs inside your program, like SQLite, but speaks the SQL of MySQL. That makes it a quick stand-in for a MySQL server in tests, without a container.

```rust,ignore
let db = Db::open("library.trixdb")?;    // or Db::in_memory()
let books = books().filter(|b| b.copies > 0).to_vec(&db)?;
```

Calls return their result, without `.await`. Several transactions can write at the same time. When two change the same rows, `db.write` runs one of them again.

It also runs in a browser, as WebAssembly for `wasm32-unknown-unknown`, with the database in memory.

## Settings

There is nothing to configure. If you open the database yourself, with `queria_trixdb::trixdb`, then `Db::new(database)` takes it, and `db.database()` gives it back.

`db.strict_mysql()` turns off what TrixDB accepts beyond MySQL. Use it in tests of an app that also runs on MySQL.

## New versions

Queria takes any TrixDB 0.2 from 0.2.3 on, so a new one doesn't need a new Queria:

```powershell
cargo update -p trixdb -p trixdb-sql
```

## Migrations

`CREATE` and `ALTER` can't be undone, as on MySQL, so a migration that fails may leave part of its work.
