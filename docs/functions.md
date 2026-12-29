# Functions and raw SQL

## Functions of the database

Columns and expressions have methods for the common functions. Queria writes them in the way of each database, so `due.add_days(14)` works on all six:

| On | Methods |
| --- | --- |
| Text | `contains`, `starts_with`, `ends_with`, `to_lowercase`, `to_uppercase`, `trim`, `trim_start`, `trim_end`, `replace`, `substring`, `concat`, `char_count`, `to_integer` |
| Numbers | `+`, `-`, `*`, `divide`, `remainder`, `abs`, `round`, `floor`, `ceil`, `to_text`, `to_float` |
| Dates and times | `year`, `month`, `day`, `hour`, `minute`, `second`, `start_of_day`, `start_of_month`, `start_of_year`, `add_seconds`, `add_days`, `add_months`, `seconds_since` |
| Anything | `coalesce`, `is_null`, `is_not_null`, `is_distinct_from`, `is_in`, `between` |

```rust
let by_month = loans()
    .filter(|l| l.due.between(today, jiff::civil::date(2027, 12, 31)))
    .group_by(|l| l.due.start_of_month())
    .select(|g| (g.key.clone(), g.count()))
    .to_vec(db)?;
```

In `contains` and the like, `%` and `_` have no special meaning.

`case` chooses a value by the first condition that is true:

```rust
let labels = books()
    .select(|b| {
        case(b.copies == 0, "none left")
            .when(b.copies == 1, "last one")
            .otherwise("free")
    })
    .to_vec(db)?;
```

## Your own

An ordinary function can combine others. It becomes part of the SQL:

```rust
fn normalized(text: Expr<String>) -> Expr<String> {
    text.trim().to_lowercase()
}

let found = authors()
    .filter(|a| normalized(a.name.into()) == "jane austen")
    .first(db)?;
```

`sql_fn!` names a function of the database that Queria doesn't know. `{0}` is the first argument:

```rust,ignore
sql_fn! {
    /// How many edits turn one text into the other.
    pub fn distance(a: String, b: String) -> i64 = "LEVENSHTEIN({0}, {1})";
}

books().filter(|b| distance(b.title, "Ema") <= 2)
```

The text is any expression, not only a call. Nothing checks it before it runs.

## Raw SQL

For a whole statement of your own, there is `sql`. A struct that derives `FromRow` takes the columns by name:

```rust
#[derive(FromRow)]
struct Decade {
    decade: i64,
    books: i64,
}

let decades: Vec<Decade> =
    sql("SELECT year / 10 * 10 AS decade, COUNT(*) AS books
         FROM books WHERE year > ? GROUP BY 1")
    .bind(1900)
    .to_vec(db)?;
```

Use `?` for each value. Three databases have numbers instead: `$1` on Postgres, `@P1` on SQL Server and `:1` on Oracle. It runs with `to_vec`, `first`, `one`, `optional` and `each`, or with `execute` if it returns no rows. The compiler can't check it, so a test should run it.
