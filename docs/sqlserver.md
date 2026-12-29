# SQL Server

```rust,ignore
let db = Db::connect("sqlserver://app:secret@db.example/library?pool_max=50")?;
let books = books().filter(|b| b.copies > 0).to_vec(&db).await?;
```

Made for SQL Server 2019 and later, and tested on 2022. The database needs compatibility level 130 or higher. It connects when first used.

## Before the first use

`db.read` and `with_many` see one moment, for which SQL Server needs snapshots. Azure has them turned on. Elsewhere, allow them once, for example in a migration of its own:

```sql
-- no-transaction
ALTER DATABASE CURRENT SET ALLOW_SNAPSHOT_ISOLATION ON;
```

Without that, `db.read` is an error that says so. It never reads something less exact instead.

Also consider `ALTER DATABASE CURRENT SET READ_COMMITTED_SNAPSHOT ON WITH ROLLBACK IMMEDIATE`. Then whoever reads doesn't wait for whoever writes, as in Postgres and MySQL.

## What it adds

- `returning` on `insert!`, `update` and `delete`, also for tables with triggers. See [Writing](writing.md#return-what-was-written).
- `.on(…)` for upserts on other unique columns: `.on(|j| (j.code, j.region))`.
- `eq_exact` and `contains_exact` for text, where upper and lower case matter.
- JSON is `serde_json::Value`, or a type of yours with `"jobs.options" = "Json<crate::Options>"` under `[types]`. It has `get`, `get_text` and `has_key`.
- A `ROWVERSION` column is a `Vec<u8>` that changes with every update. Compare it in the filter of an update to notice that somebody was quicker.

A queue that several workers share fits in one statement:

```rust,ignore
let claimed = jobs()
    .filter(|j| j.state == JobState::Ready)
    .order_by(|j| j.id)
    .take(10)
    .returning(|j| j)
    .update(&db, |j| set!(j { state: JobState::Running }))
    .await?;
```

## Text

Comparisons follow the collation of the column. The usual ones ignore upper and lower case, and all of them ignore spaces at the end: `"Emma"` equals `"emma "`. So do `contains`, `starts_with`, `ends_with` and `replace` about case, but spaces count there. For a token, use `eq_exact`.

Use `NVARCHAR` for what people write. A `VARCHAR` column only has the characters of its collation, and SQL Server quietly turns the others into `?`.

Queria sends a text of plain ASCII as `VARCHAR`, and any other as `NVARCHAR`. That way an index on a `VARCHAR` column works. In your own SQL, say the type where it matters, as for a hash: `HASHBYTES('SHA2_256', CAST(@P1 AS NVARCHAR(100)))`.

With the usual collation of the server, every emoji equals every other, and also an empty text. If your users write them, give the column `COLLATE Latin1_General_100_CI_AS_SC`, which tells them apart and still ignores case.

`char_count` counts characters. `substring` counts an emoji as two, unless the collation of the column has `_SC` in its name.

## What works differently

- After a statement fails, nothing of its transaction is saved. `write` then returns an error, even if the closure goes on. Put a part that may fail in `tx.nested(async |tx| …)`. Some errors, such as text that isn't a number, make SQL Server undo the whole transaction, and then `nested` can't help.
- `returning` has the columns of the row itself, but can't follow a link. It has the row as the statement wrote it, before triggers change it. With an `INSTEAD OF` trigger, it and `id` are an error.
- An upsert finds a row with NULL in an `.on(…)` column, since a unique key here has room for only one NULL. If it finds several rows, as with a filtered index, it is an error and changes nothing.
- An aggregate, or what `group_by` groups by, can't have a query in it, such as `t.max(|a| a.books().count())`. Queria says so before it runs.
- `for_update` locks the rows of every table in the query, and other rows that the server had to look at.
- Without `READ_COMMITTED_SNAPSHOT`, a query by itself can lose a deadlock against a transaction, which is a conflict error. Only `write` tries again by itself.
- A cancelled call, for example by a timeout, ends its transaction and closes its connection. The server stops at once.
- A function of yours that returns `BIT` needs a comparison in `sql_fn!`: `"dbo.is_open({0}) = 1"`.
- Connections use English messages (`SET LANGUAGE us_english`), because that is where the server names a constraint.

## Types

- `DATETIME2` and `TIME` keep seven decimal places, and Queria six. Declare `DATETIME2(6)` if the server fills in the time and you look for that value later.
- `DATETIMEOFFSET` is a `jiff::Timestamp`. `year()`, `start_of_day()` and the like give those of UTC, whatever the offset was.
- The old `DATETIME` counts in steps of 1/300 of a second, so it often doesn't equal the time you wrote. Prefer `DATETIME2`.
- `MONEY` is a `Decimal`. Above 900 billion the driver would round it, and that is an error. Prefer `DECIMAL(19, 4)`.
- `DECIMAL` keeps all 38 digits. A `rust_decimal::Decimal` has room for 28.
- `VARBINARY` values that differ only in zeros at the end are equal, also for a unique key or an upsert.
- A `FLOAT` closer to zero than 2.2e-308 can only be sent by itself. In a list, or with several rows, it is an error.
- JSON is `NVARCHAR(MAX)`. With `CHECK (ISJSON(options) = 1)` on the column, `queria generate` knows that it is JSON.

## Many rows and long lists

Many rows are one parameter, in JSON, and so is a list of more than 64 values for `is_in`. So neither has a limit, and every length uses the same plan. An insert sends 1000 rows at a time, all in one transaction. The rows of an upsert, or of an insert with `or_ignore`, run one after the other on the server, with one trip for all of them. Only rows with a computed text or decimal number need a trip each.

## Migrations

A line with `GO` ends a batch, as in Microsoft's tools. `CREATE VIEW`, `CREATE PROCEDURE` and `CREATE TRIGGER` must be alone in one. Each file runs in a transaction, so one that fails leaves nothing behind.

## Encryption

Connections are encrypted, and the server's certificate is checked against the authorities of your system. The options in the URL:

| | |
| --- | --- |
| `ca_certificate=ca.pem` | also trusts this authority |
| `trust_server_certificate=true` | trusts any server. Only for one on your own computer |
| `encrypt=false` | encrypts only the password, and checks nothing |

For anything else, such as signing in with Windows (the driver's feature `winauth`) or with a token of Azure, make a `Config` of the driver, which is `queria_sqlserver::tiberius`, and use `Db::with_config`. An instance with a name needs its port in the URL.

## Trips to the server

A read or a write of one statement waits for the server once. A transaction waits once to begin, once for each call and once for the commit. `update_one`, `delete_one`, an upsert of several rows and `with_many` are such transactions by themselves, and wait three times.

## In Docker

The image of SQL Server only starts for who accepts Microsoft's license. `queria generate` uses it if you set `ACCEPT_EULA=Y`, and otherwise tells you so. With a server of yours, use `--server sqlserver://…`.
