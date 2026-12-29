# Insert, update and delete

## Insert

Name the columns as in a struct. A variable with the name of its column can stand alone:

```rust
let id = insert!(Author { name: "Jane Austen", country: "England" }).id(db)?;
insert!(Book { title: "Emma", author_id: id, copies: 2 }).run(db)?;
```

Leaving out a required column doesn't compile. A column that can be NULL, or that has a default, can be left out.

A list becomes one insert, and all of its rows are saved or none. You can also insert whole structs, or skip the rows that exist:

```rust
insert!(Book { title, author_id: id } for title in &titles).run(db)?;
insert!(Book { id: 1, title: "Emma", author_id: id }).or_ignore().run(db)?;

let list: Vec<Book> = books().take(10).to_vec(db)?;
books().insert(db, &list)?;
```

`upsert!` overwrites the row if its key exists. Columns after `keep` are only written the first time:

```rust
upsert!(Book { id: 7, title: "Emma", author_id: id, copies: 3 } keep copies).run(db)?;
```

## Update

There are three ways to say what changes. They send the same SQL:

```rust
let book = || books().filter(|b| b.id == id);

// Like `insert!`. Good for many columns.
book().update(db, |b| set!(b { title: &name, copies: b.copies + 1 }))?;

// Assignments, inside `#[queries]`. Good with an `if`.
book().update(db, |b| {
    b.copies += 1;
    if only_free {
        b.title = &name;
    }
})?;

// A list, without any macro.
book().update(db, |b| [b.copies.set(b.copies + 1)])?;
```

In `set!`, as in `insert!`, a variable with the name of its column can stand alone: `set!(b { title, copies })`.

`update` returns how many rows it found. `update_one` returns whether it found the row, and changes nothing if it finds several:

```rust
let still_out = loans()
    .filter(|l| l.id == id && l.state == LoanState::Out)
    .update_one(db, |l| set!(l { state: LoanState::Returned }))?;
```

## Values don't need `clone()`

Every value can be a reference: `&String`, `&str`, `&Option<T>`, and `&YourType`. A column that can be NULL also takes an `Option` of one, such as the `Option<&str>` that `name.as_deref()` gives. References matter inside `db.write`, whose closure can run again and so can't give its variables away:

```rust
let country: Option<&str> = None;
db.write(|tx| {
    authors()
        .filter(|a| a.id == id)
        .update(tx, |a| set!(a { name: &name, country }))
})?;
```

Only the list form, `.set(…)`, doesn't take an `Option` of a reference.

## Delete

```rust
loans().filter(|l| l.state == LoanState::Returned).delete(db)?;
let gone = loans().filter(|l| l.id == id).delete_one(db)?;     // bool
```

An update or delete without a filter is an error, so that a forgotten one can't empty a table. If you mean every row, say so:

```rust
loans().everything().delete(db)?;
```

## Return what was written

On every database except MySQL and TrixDB, `returning` gives something of each row, as it is afterwards, in the same statement:

```rust
let (id, copies) = insert!(Book { title: "Persuasion", author_id: id })
    .returning(|b| (b.id, b.copies))
    .one(db)?;
let renewed = loans()
    .filter(|l| l.reader == "Ana")
    .returning(|l| l)
    .update(db, |l| set!(l { due: l.due.add_days(14), renewals: l.renewals + 1 }))?;
```

There, an upsert can also look at other unique columns than the key: `upsert!(…).on(|b| (b.title, b.author_id)).run(db)`.

## See the SQL

```rust
let loan = loans().filter(|l| l.id == id);
let statement = loan.update_sql(|l| set!(l { renewals: 0 }))?;
let statements = insert!(Author { name: "Iris Murdoch" }).to_sql()?;
```

An insert gives a list, as many rows can need several statements. `delete_sql` does the same for a delete.
