# Transactions

Each call that takes `db` is a transaction of its own. `write` makes several calls one:

```rust
db.write(|tx| {
    let book = books().filter(|b| b.id == id).for_update().one(tx)?;
    if book.copies == 0 {
        return Err(queria_sqlite::Error::other("no copies left"));
    }
    books().filter(|b| b.id == id).update(tx, |b| set!(b { copies: b.copies - 1 }))?;
    insert!(Loan { book_id: id, reader: &name, due: today }).run(tx)?;
    Ok(())
})?;
```

It saves on `Ok`, and undoes everything on `Err` or a panic. Use `tx` for every call inside, not `db`.

On Postgres and MySQL the closure is asynchronous, and gets `tx` by value:

```rust,ignore
db.write(async |tx| {
    let book = books().filter(|b| b.id == id).for_update().one(&tx).await?;
    // …
    Ok(())
})
.await?;
```

## The closure can run again

When another transaction gets in the way, the database undoes one of the two. `write` then runs its closure again, and gives up after ten tries. So don't send an email in it. Do that after the commit:

```rust
db.write(|tx| {
    insert!(Author { name: &name }).run(tx)?;
    tx.after_commit(|| println!("saved"));
    Ok(())
})?;
```

## Read one moment

Inside `read`, every query sees the same moment, whatever others write meanwhile. Writing in it doesn't compile:

```rust
let (books, authors) = db.read(|tx| {
    Ok((books().count(tx)?, authors().count(tx)?))
})?;
```

## Two at the same time

Two transactions can read the same value, and then overwrite each other's change. `for_update()` locks the rows that you read until the transaction ends. `db.serializable()` gives a `Db` whose transactions behave as if each ran alone. On SQLite only one transaction writes at a time, so neither is needed.

An update that computes from the row, such as `copies: b.copies - 1`, is always safe.

## Undo only a part

An error inside `nested` undoes what that part did, and the transaction goes on if you handle it:

```rust
db.write(|tx| {
    let extra = tx.nested(|tx| insert!(Author { id, name: &name }).run(tx));
    if extra.is_err() {
        println!("that author exists already");
    }
    Ok(())
})?;
```

## By hand

When a transaction doesn't fit in a closure, begin it yourself. Dropping it undoes it:

```rust
let tx = db.begin()?;
insert!(Author { name: &name }).run(&tx)?;
tx.commit()?;
```

It can't run again after a conflict, so prefer `write`.

## Errors

`write` and `read` use the crate's own `Error`. To leave with one of yours, use `try_write` and `try_read`, with any type that implements `From<Error>`.

An error knows what went wrong in the database:

```rust
let result = insert!(Author { id: 1, name: &name }).run(db);
if let Err(error) = &result
    && error.is_unique_violation()
{
    println!("taken");
}
```

`error.kind()` tells apart unique, foreign key, not-null and check constraints, and conflicts. `error.violates("name")` compares the name of the constraint, where the database gives one.
