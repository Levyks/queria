# Tests

`test` gives each test its own database, with your migrations applied:

```rust,ignore
#[queria_sqlite::test(crate::schema::MIGRATIONS)]
fn a_returned_book_is_free(db: Db) {
    let author_id = insert!(Author { name: "Jane Austen" }).id(&db).unwrap();
    let book_id = insert!(Book { title: "Emma", author_id }).id(&db).unwrap();
    lend(&db, book_id, "Ana").unwrap();
    give_back(&db, book_id).unwrap();
    assert_eq!(free_books(&db).unwrap().len(), 1);
}
```

Tests run at the same time without seeing each other.

| Database | Where the test's database is |
| --- | --- |
| SQLite and TrixDB | In memory. The migrations run once, and every test gets a copy |
| Postgres | On the server in `QUERIA_POSTGRES_URL`, made for this test and dropped afterwards |
| SQL Server | The same, with `QUERIA_SQLSERVER_URL` |
| Oracle | A new user on the server in `QUERIA_ORACLE_URL`, dropped afterwards |
| MySQL | Not supported. Make a database yourself |

With a server the test is asynchronous:

```rust,ignore
#[queria_postgres::test(crate::schema::MIGRATIONS)]
async fn a_returned_book_is_free(db: Db) {
    // …
}
```

The user in the address must be allowed to create databases, or users on Oracle. For Postgres:

```powershell
docker run -d -e POSTGRES_HOST_AUTH_METHOD=trust -p 127.0.0.1:5432:5432 postgres
$env:QUERIA_POSTGRES_URL = "postgres://postgres@127.0.0.1/postgres"
cargo test
```

Leave out the migrations for an empty database: `#[queria_sqlite::test]`.

## Worth testing

The compiler checks queries against your structs. These two tests check the rest:

- Run `queria check` in CI, so that the structs can't fall behind the migrations.
- Run every `sql("…")` at least once, since nothing else looks at its text.
