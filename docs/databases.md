# How the databases differ

Your queries look the same on all four. What differs is where the database runs, and what it can do.

| | SQLite | TrixDB | Postgres | MySQL |
| --- | --- | --- | --- | --- |
| Crate | `queria-sqlite` | `queria-trixdb` | `queria-postgres` | `queria-mysql` |
| Runs | in your program | in your program | on a server | on a server |
| Calls | return the result | return the result | `.await`, on tokio | `.await`, on tokio |
| Writes at the same time | one | many | many | many |
| `returning` | yes | no | yes | no |
| Upsert on other unique columns | yes | no | yes | no |
| `#[test]` with its own database | yes | yes | yes | no |
| Tested on | 3.55, compiled in | 0.2.3 | 13 and 18 | 8.4 |

MariaDB isn't supported.

An app uses one adapter. Moving to another database means changing the crate, translating the migrations, and adding or removing `.await`. The compiler finds the queries that use something the new one lacks.

## Connections

`Db` is cheap to clone, and every clone is the same database. Share it freely. It reuses connections and their prepared statements by itself:

| | Keeps | When all are busy |
| --- | --- | --- |
| SQLite | one connection that writes, and up to 16 idle ones that read | writes wait for each other, and reads never wait |
| TrixDB | up to 64 idle sessions | it makes another, so a call never waits |
| Postgres | up to 20 connections, or `?pool_max=50` | calls wait |
| MySQL | up to 100 connections, or `?pool_max=20` | calls wait |

After something like `SET` or `PRAGMA`, or a call that was cancelled midway, a connection is cleaned or thrown away before anyone else gets it.

For what Queria doesn't cover, you can use the driver itself: `db.with_connection(…)` on SQLite, `db.session()` on TrixDB, `db.client()` on Postgres and `db.pool()` on MySQL.

Each adapter gives you its driver too, in the version that fits: `queria_sqlite::rusqlite`, `queria_trixdb::trixdb`, `queria_postgres::tokio_postgres` and `queria_mysql::mysql_async`. You only add the driver to your own `Cargo.toml` to turn on one of its features.
