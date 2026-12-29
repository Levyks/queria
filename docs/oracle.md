# Oracle

```rust,ignore
let db = Db::connect("oracle://me:secret@localhost:1521/FREEPDB1?pool_max=50")?;
let books = books().filter(|b| b.copies > 0).to_vec(&db).await?;
```

It connects when first used, and needs no Oracle client.

**This adapter is experimental**, and tested on versions 11g, 19, 21 and 23. Test it with your own data before you depend on it. It needs version 11.2 or newer. [What 11g can't do](#oracle-11g)

## The driver

We wrote our own, [`oracle-thin`](https://github.com/Levyks/oracle-thin), because none of the others did what Queria needs. It is a crate by itself, which you can also use without Queria. Compared with the other two drivers in pure Rust, Oracle's `oracledb` and `oracle-rs`:

- **It is async**, on tokio. Oracle's own blocks a thread for each call.
- **It is faster** in most of what we measured, and about equal in the rest. With a millisecond to the server and back, it reads 100,000 rows in 57 ms, and Oracle's in 336 ms. [All measurements](https://levyks.github.io/oracle-thin/performance/)
- **It is more reliable and correct** in our tests, which ran the same cases through it and Oracle's. That one ends the program, waits forever or returns wrong data in [some of them](https://levyks.github.io/oracle-thin/guides/which-driver/#bugs-in-oracles-driver).
- **It works with Oracle 11g**, which the others don't.

**It is also young.** Its first version is from December 2026, and it has had little use outside our tests, which run on real servers of versions 11g, 19c, 21c and 23ai. If something goes wrong, [tell us](https://github.com/Levyks/oracle-thin/issues).

## Names

A name without upper-case letters is what Oracle makes of it when it stands without quotes: `#[table("books")]` is the table `BOOKS`. A name with an upper-case letter is taken as it is, so `#[column("Title")]` is `"Title"`. For a name that has only lower-case letters in the database, write the quotes too: `#[column("\"title\"")]`. `queria generate` does this for you.

## Empty text is NULL

Oracle doesn't tell them apart, so Queria doesn't pretend that it does. Storing `""` or comparing with it is an error that says so, also inside a `case` or `coalesce`, and so are empty bytes. Use `None` and `is_null()`.

What an expression leaves of a text can still be empty, as in `b.title.trim()`. It is read as `""`, or as `None` if it can be NULL.

## How values are kept

| In Rust | In the database |
| --- | --- |
| `i64` | `NUMBER(18)`, or a `NUMBER` that is an identity or a key that a trigger fills |
| `Decimal` | `NUMBER`, `NUMBER(12, 3)` |
| `f64` | `BINARY_DOUBLE`, `FLOAT` |
| `bool` | `NUMBER(1)` with 0 or 1, or `BOOLEAN` of version 23 |
| `String` | `VARCHAR2`, `NVARCHAR2`, `CHAR`, `CLOB` |
| `Vec<u8>` | `RAW`, `BLOB` |
| `uuid::Uuid` | `RAW(16)` |
| date and time | `DATE`, which has no fractions of a second, or `TIMESTAMP` |
| date | `DATE`. If one has a time, reading it is an error |
| timestamp | `TIMESTAMP WITH TIME ZONE`, with or without `LOCAL` |
| time of day | `INTERVAL DAY(0) TO SECOND` |
| JSON | `JSON`, or `VARCHAR2` or `CLOB` with `CHECK (… IS JSON)` |

- Connections use UTC. They don't depend on any `NLS` setting.
- `WITH LOCAL TIME ZONE` can't be read if the database's own time zone has a name such as `Europe/Warsaw`. That is an error.
- Digits after the millionth of a second are cut off.
- Text from a `CHAR` comes with the spaces that fill it, and only equals a text that has them too.
- A `CLOB` can't be compared with `==`, sorted or grouped. `contains` and `is_null` work.
- In a `CLOB` and an `NVARCHAR2`, `char_count` counts a character such as 😀 as two, and `substring` can cut it in half.
- Before October 1582, Oracle counts days in the older calendar. Such dates are kept as they are, but `add_days` and `seconds_since` give other results than Rust.

## What it adds

- `returning` on `insert!`, `update` and `delete`, for any number of rows. See [Writing](writing.md#return-what-was-written). An expression in it must have a type that Queria knows, so it can't be a function of yours.
- `.on(…)` for upserts, which are a `MERGE`.
- Text has `contains_ignore_case`, `starts_with_ignore_case`, `eq_ignore_case`, and `matches` for regular expressions.

## What works differently

- An upsert and `or_ignore` look at the primary key. For an upsert, you can name other unique columns: `.on(|j| (j.code, j.region))`. A clash with any other unique column is an error, and with `db.serializable()` it counts as a conflict, as Oracle doesn't tell the difference. `or_ignore` can't be combined with `returning`.
- If columns of `.on(…)` are NULL, an upsert does what a unique key does: with a value in another column, NULL is equal to NULL, and with all of them NULL, there is always room for a new row.
- Joining a NULL to a text with `concat` leaves the text as it is.
- `for_update` can't be combined with `take` in a query with a `join`. Put the rows to lock in a query of their own.
- `CREATE TABLE` and the like save the transaction so far.
- A call that fails undoes only itself, so a transaction can go on.
- Inside `db.write`, the two statements of `with_many` can see different moments. In `db.read`, and used directly, they see the same one.
- Oracle can't read a table that was made or changed a moment ago in a transaction like that of `db.read`. If this program did it, Queria chooses another kind for a few seconds, which doesn't notice when somebody else empties a table with `TRUNCATE`. If another program did, the error is an `ErrorKind::Conflict`.
- A cancelled call ends its transaction, and nothing of it is saved. The server stops working on it, except while it waits for a lock.

## Keys from a trigger

A key that a `BEFORE INSERT` trigger fills, usually from a sequence, is `#[default]` in the struct, and `queria generate` writes that. Leave it out of an insert, and `id` returns it:

```sql
CREATE SEQUENCE books_seq;
CREATE TRIGGER books_key BEFORE INSERT ON books FOR EACH ROW
BEGIN
    IF :new.id IS NULL THEN SELECT books_seq.NEXTVAL INTO :new.id FROM dual; END IF;
END;
/
```

Since version 12.1, an identity column does the same: `id NUMBER GENERATED ALWAYS AS IDENTITY PRIMARY KEY`.

## Oracle 11g

Queries, writes, transactions and migrations work as on newer versions. Queria finds out the version when it connects, and writes its SQL for that. `to_sql` knows no server, so it shows the SQL for 12.1 and newer. For `take`, `skip` and lists of more than 1000 values, 11g gets another one with the same result.

- Identity columns don't exist, so [a trigger](#keys-from-a-trigger) makes the keys.
- Nothing checks JSON, as `IS JSON` doesn't exist. `Json<T>` works in every text column, and `queria generate` needs it under `[types]`. After an upgrade, `check_schema` asks for the check.
- A query inside another that uses its columns can't have `skip`, or `take` together with `order_by`, `distinct` or `group_by`. Queria says so before it sends anything. `first`, `take(1)` with `as_value`, and `take` in a condition with `is_not_empty` work.
- Such a `first` can't be of a `CLOB`, which is ORA-00932.
- Names can have 30 bytes.

## Your own SQL

Parameters are `:1`, `:2` and so on, or names. A block needs no `/` at its end:

```rust,ignore
sql("BEGIN library.lend(:1, :2); END;").bind(book).bind(reader).execute(&db).await?;
```

After a block or `CALL`, the connection gets its `NLS` settings, schema, client identifier and packages back before anyone else uses it. If a context or the roles changed, which only the database can undo, the connection is closed.

Some things stay: other settings that a procedure changed with `ALTER SESSION`, locks of `DBMS_LOCK`, rows in a temporary table with `ON COMMIT PRESERVE ROWS`, and what a function changed while a `SELECT` or `UPDATE` called it.

## Migrations

A statement ends with `;`. As in SQL*Plus, a block and everything that contains one, such as `CREATE TRIGGER`, ends with a line that has only `/`. Other commands of SQL*Plus don't work.

Oracle can't undo `CREATE TABLE`, so a file can stop halfway. That is an error the next time too, until somebody repairs it and corrects the table `QUERIA_MIGRATIONS`. A file that only changes rows is saved as a whole or not at all. A procedure or trigger that doesn't compile is an error with its line.

Several programs can start at once: one does the work, and the others wait.

## Tests and generating structs

`#[queria_oracle::test(MIGRATIONS)]` makes a user for each test on the server in `QUERIA_ORACLE_URL`, and drops it afterwards. `queria generate` does the same with `--server`, or uses a container. Both need a user who may create others, such as `system`.

## Encryption

`?tls=true` encrypts and checks the server's certificate. For an authority of your own, use `?tls_certificates=ca.pem`. Wallets aren't read.

## Trips to the server

A read by itself waits for the server once, and a write twice, as saving it is a trip of its own. A list of rows is sent at once. `db.read` waits once more to start.
