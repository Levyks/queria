# Coming from EF Core

Queria is inspired by LINQ and Entity Framework Core. Queries read much the same: a closure in Rust takes the place of a lambda in C#, and becomes SQL. What Queria leaves out on purpose is the `DbContext`: nothing is tracked, and nothing is saved later.

## The same query in both

```csharp
var found = await db.Books
    .Where(b => b.Author.Country == "Brazil" && b.Year >= 1950)
    .OrderBy(b => b.Title)
    .Select(b => new { b.Title, Author = b.Author.Name })
    .ToListAsync();
```

```rust
let found = books()
    .filter(|b| b.author().country == "Brazil" && b.year >= 1950)
    .order_by(|b| b.title)
    .select(|b| row!(Found { b.title, author: b.author().name }))
    .to_vec(db)?;
```

## What is called what

| EF Core | Queria |
| --- | --- |
| `Where` | `filter` |
| `Select(b => new { … })` | `select(\|b\| row!(Name { … }))` |
| `ToListAsync` | `to_vec` |
| `FirstOrDefaultAsync` | `first` |
| `SingleAsync`, `SingleOrDefaultAsync` | `one`, `optional` |
| `AnyAsync`, `CountAsync` | `exists`, `count` |
| `b.Author.Name` | `b.author().name` |
| `b.Loans.Any(…)`, `b.Loans.Count(…)` | `b.loans().any(…)`, `b.loans().filter(…).count()` |
| `Include(b => b.Loans)` | `with_many(\|b\| b.loans())` |
| `ExecuteUpdateAsync`, `ExecuteDeleteAsync` | `update`, `delete` |
| `ToQueryString` | `to_sql` |
| `FromSql`, `SqlQuery` | `sql` |
| `HasDbFunction` | `sql_fn!` |
| A value converter | `#[derive(SqlType)]` or `#[derive(SqlEnum)]` |

## What works differently

**There is no change tracking.** A row is a plain struct. To change it in the database, say what changes:

```rust
books().filter(|b| b.id == id).update_one(db, |b| set!(b { copies: b.copies - 1 }))?;
```

There is no `SaveChanges`. Each call is saved at once, and [a transaction](transactions.md) makes several one.

**Nothing loads lazily.** `b.author()` only exists inside a query. A row has the foreign key, `author_id`, and not the author.

**The schema comes from SQL.** You write the migrations, and `queria generate` writes the structs from them. EF Core usually goes the other way.

**NULL works as in SQL.** EF Core adds conditions so that `!=` behaves as in C#. Queria doesn't: `b.year != 1977` leaves out books without a year. Use `is_distinct_from` to include them.

**What can't become SQL doesn't compile.** In EF Core you find out when the query runs.
