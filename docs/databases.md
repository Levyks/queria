# How the databases differ

Your queries look the same on all six. What differs is where the database runs, and what it can do.

Two run in your program, and their calls return the result:

| | SQLite | TrixDB |
| --- | --- | --- |
| Crate | `queria-sqlite` | `queria-trixdb` |
| Writes at the same time | one | many |
| `returning` | yes | no |
| Upsert on other unique columns | yes | no |
| `#[test]` with its own database | yes | yes |
| Tested on | 3.55, compiled in | 0.2.3 |

Four run on a server, and their calls need `.await`, on tokio:

| | Postgres | MySQL | SQL Server | Oracle |
| --- | --- | --- | --- | --- |
| Crate | `queria-postgres` | `queria-mysql` | `queria-sqlserver` | `queria-oracle` |
| Writes at the same time | many | many | many | many |
| `returning` | yes | no | yes, without links | yes |
| Upsert on other unique columns | yes | no | yes | yes |
| `#[test]` with its own database | yes | no | yes | yes |
| Tested on | 13 and 18 | 8.4 | 2022 | 11g, 19, 21 and 23, [experimental](oracle.md) |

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
| SQL Server and Oracle | up to 20 connections, or `?pool_max=50` | calls wait |

After something like `SET` or `PRAGMA`, or a call that was cancelled midway, a connection is cleaned or thrown away before anyone else gets it.

For what Queria doesn't cover, you can use the driver itself: `db.with_connection(…)` on SQLite, `db.session()` on TrixDB, `db.pool()` on MySQL, and `db.client()` on the others.

Each adapter gives you its driver too, in the version that fits: `queria_sqlite::rusqlite`, `queria_trixdb::trixdb`, `queria_postgres::tokio_postgres`, `queria_mysql::mysql_async`, `queria_sqlserver::tiberius` and `queria_oracle::oracle_thin`. You only add the driver to your own `Cargo.toml` to turn on one of its features.
