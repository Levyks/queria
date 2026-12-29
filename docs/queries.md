# Queries

A query is a value that describes SQL. Nothing runs until you call a method that takes `db`.

```rust
let found = books()
    .filter(|b| b.year >= 1950 && b.copies > 0)
    .order_by(|b| (b.year.desc(), b.title))
    .take(20)
    .to_vec(db)?;
```

## Run it

| Method | Gives |
| --- | --- |
| `.to_vec(db)` | every row |
| `.first(db)` | the first row, or `None` |
| `.one(db)` | the only row. None or several is an error |
| `.optional(db)` | the only row, or `None`. Several is an error |
| `.exists(db)` and `.count(db)` | `bool` and `i64` |
| `.min(db, …)`, `.max(db, …)`, `.sum(db, …)` | one value |
| `.each(db, …)` | nothing. It calls you for each row, without collecting them |

With a database on a server, add `.await`.

## Conditions

Inside `#[queries]`, a filter uses the operators of Rust. The attribute goes on a function, a module or an `impl`:

```rust
#[queries]
fn old_books(db: &Db, before: i64) -> Result<Vec<Book>> {
    books().filter(|b| b.year < before || b.year.is_null()).to_vec(db)
}
```

Without the attribute, the same operators are methods: `b.year.lt(before).or(b.year.is_null())`.

Conditions are values too. A function with the attribute can return one, and `Cond::any` and `Cond::all` combine a list:

```rust
#[queries]
fn late(l: Loans, today: Date) -> Cond {
    l.state == LoanState::Out && l.due < today
}

let count = loans().filter(|l| late(l, today)).count(db)?;
let found = books()
    .filter(|b| Cond::any(titles.iter().map(|word| b.title.contains(word))))
    .to_vec(db)?;
```

Because a query is a value, optional filters are ordinary code:

```rust
let mut found = books();
if let Some(title) = title {
    found = found.filter(|b| b.title.contains(title));
}
if only_free {
    found = found.filter(|b| !b.loans().any(|l| l.state == LoanState::Out));
}
let total = found.clone().count(db)?;
let page = found.order_by(|b| b.title).skip(40).take(20).to_vec(db)?;
```

Three things to know:

- **NULL works as in SQL.** `b.year != 1977` doesn't find books without a year. `b.year.is_distinct_from(1977)` does.
- **Comparing with an `Option` doesn't compile**, since it could mean "is NULL" or "skip this filter". Write `.is_null()` or `if let`.
- **The column goes first**, unless the other side is a literal: `b.copies == wanted` or `3 == b.copies`, but not `wanted == b.copies`.

`is_in` takes a list or another query. An empty list finds nothing:

```rust
let these = books().filter(|b| b.id.is_in(&ids)).to_vec(db)?;
let brazilian = authors().filter(|a| a.country == "Brazil").select(|a| a.id);
let theirs = books().filter(|b| b.author_id.is_in(brazilian)).to_vec(db)?;
```

## Follow links

A foreign key works in both directions. Queria puts what you use into the same statement, as a join or a subquery:

```rust
let shelf = books()
    .select(|b| row!(OnShelf {
        b.title,
        author: b.author().name,
        out: b.loans().filter(|l| l.state == LoanState::Out).count(),
        last_reader: b.loans().order_by_desc(|l| l.due).first(|l| l.reader),
    }))
    .to_vec(db)?;
```

To load rows with their children, use `with_many`. It sends two statements, however many rows there are:

```rust
let with_loans: Vec<(Book, Vec<Loan>)> = books().with_many(|b| b.loans()).to_vec(db)?;
```

## Choose what comes back

Without `select`, you get whole rows. With it, you get what the closure returns:

```rust
let titles: Vec<String> = books().select(|b| b.title).to_vec(db)?;
let pairs: Vec<(String, String)> =
    books().select(|b| (b.title, b.author().name)).to_vec(db)?;
```

`row!(Name { … })` makes a struct from the fields. The same name twice in one `#[queries]` module means the same struct. If the macro can't tell the type of a field, the error asks you to write it: `total: i64 = …`. Your own structs work as well.

## Join and group

```rust
let lent = books()
    .left_join(loans(), |b, l| l.book_id == b.id)
    .select(|(b, l)| (b.title, l.reader))               // the reader is an Option
    .to_vec(db)?;

let busy = loans()
    .filter(|l| l.state == LoanState::Out)
    .group_by(|l| l.reader)
    .having(|g| g.count() >= 2)
    .order_by_desc(|g| g.count())
    .select(|g| row!(Busy { reader: g.key, books: g.count(), next: g.min(|l| l.due) }))
    .to_vec(db)?;
```

A group has `count`, `count_where`, `count_distinct`, `sum`, `avg`, `min` and `max`. `.totals()` gives the same for the whole table, without groups.

## See the SQL

`to_sql`, `count_sql` and `exists_sql` return the statement instead of running it, without needing a server. `statement.sql` and `statement.params` have its parts.

The same query always gives the same SQL text, so the database can keep its plan. Values are sent apart from the text, never put into it. The one exception is the number of `take` on SQLite.
