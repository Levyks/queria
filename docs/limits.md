# Known limits

- `with_many` can be used once in a query, without `take` inside it.
- A link needs a key with one column.
- `filter` and `order_by` can't follow `take` or `skip`.
- Queries inside another macro are rewritten only if its arguments are ordinary expressions, as in `assert_eq!`.
- A table in another module needs its path: `#[belongs_to(crate::stock::Shelf)]`.
- `is_in` can have 32,766 values on SQLite and 65,535 on MySQL, less the other values of the query. On Postgres, SQL Server and Oracle there is no limit, except for times of day on Oracle.
- SQLite refuses more than 1,000 conditions in one `Cond::any`.
- There are no window functions, unions or common table expressions. Use [raw SQL](functions.md#raw-sql).
- Some mistakes only appear when a query runs, such as a database that doesn't match the structs. `check_schema` finds that at the start.

Queria doesn't track changes and doesn't load anything lazily, unlike [EF Core](from-ef-core.md), which inspired it. That isn't a limit to be lifted: you always see where a query is sent.
