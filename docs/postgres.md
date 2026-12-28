# Postgres

```rust,ignore
let db = Db::connect("postgres://me@localhost/library?pool_max=50")?;
let books = books().filter(|b| b.copies > 0).to_vec(&db).await?;
```

Tested on versions 13 and 18. It connects when first used.

## What it adds

- `returning` on `insert!`, `update` and `delete`. See [Writing](writing.md#return-what-was-written).
- Enums made with `CREATE TYPE` become Rust enums, one for each type.
- Arrays are `Vec<T>`: `tags.has("x")`, `tags.has_any(["x", "y"])`, `has_all` and `item_count`.
- JSON is `serde_json::Value`, or a type of yours with `"jobs.options" = "Json<crate::Options>"` under `[types]`. It has `get`, `get_text`, `contains_json` and `has_key`.
- Text has `contains_ignore_case`, `starts_with_ignore_case`, `eq_ignore_case`, and `matches` for regular expressions.
- Other types need a wrapper: `#[derive(SqlType)] #[sql(type = "inet")] struct Address(String);`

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

## What works differently

- An upsert looks at the primary key. For other unique columns, name them: `.on(|j| (j.code, j.region))`.
- After a statement fails, Postgres accepts nothing more in that transaction. `write` then returns an error, even if the closure goes on. Put a part that may fail in `tx.nested(async |tx| …)`.
- `for_update` locks the rows of the first table and of a `join`. Postgres can't lock those that a `left_join` or a link adds.
- Inside `db.write`, the two statements of `with_many` can see different moments. In `db.read`, and used directly, they see the same one.
- A cancelled call, for example by a timeout, ends its transaction. Nothing of it is saved.

## Encryption

Encrypted connections always check the server's certificate. For one of your own, use `?sslmode=require&sslrootcert=ca.pem`.

## Trips to the server

The network decides how fast a call is, so Queria waits for the server as little as it can. A read or a write by itself waits once. A transaction waits once for each call and once for the commit, as `BEGIN` travels with the first statement. Many rows are sent at once.

A list of any length is one parameter, so `is_in` always uses the same prepared statement.
