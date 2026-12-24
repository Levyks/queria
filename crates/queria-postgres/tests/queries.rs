//! Forms of queries whose SQL Postgres is stricter about than MySQL. These need the server
//! that `common` describes.

use queria_postgres::prelude::*;
use queria_postgres::{Migration, test};

const MIGRATIONS: &[Migration] = &[Migration {
    name: "V1__items.sql",
    sql: "CREATE TABLE items (
              id integer PRIMARY KEY, parent integer REFERENCES items(id), label text,
              price numeric NOT NULL
          );
          INSERT INTO items VALUES (1, NULL, 'a', 1.5), (2, 1, 'b', 2.5), (3, 1, NULL, 2.5),
                                   (4, 2, 'b', 0);",
}];

#[table("items")]
#[derive(Clone, Debug, PartialEq)]
struct Item {
    #[key]
    id: i64,
    #[belongs_to(Item, one = above, many = below)]
    parent: Option<i64>,
    label: Option<String>,
    price: rust_decimal::Decimal,
}

fn number(text: &str) -> rust_decimal::Decimal {
    text.parse().unwrap()
}

#[test(MIGRATIONS)]
#[queries]
async fn slices_and_counts(db: Db) {
    let db = &db;
    let ids = async |query: Query<Items>| query.select(|i| i.id).to_vec(db).await.unwrap();
    let sorted = || items().order_by(|i| i.id);
    assert_eq!(ids(sorted().skip(2)).await, [3, 4]);
    assert_eq!(ids(sorted().skip(1).take(2)).await, [2, 3]);
    assert_eq!(sorted().take(3).count(db).await.unwrap(), 3);
    assert_eq!(items().select(|i| i.price).distinct().count(db).await.unwrap(), 3);
    assert_eq!(items().group_by(|i| i.price).select(|g| g.count()).count(db).await.unwrap(), 3);
    assert!(items().filter(|i| i.id > 3).exists(db).await.unwrap());
    let nulls = items().order_by(|i| (i.label.desc().nulls_last(), i.id.desc()));
    assert_eq!(ids(nulls).await, [4, 2, 1, 3]);
    let nulls = items().order_by(|i| (i.label.asc().nulls_first(), i.id));
    assert_eq!(ids(nulls).await, [3, 1, 2, 4]);
    let mut seen = Vec::new();
    let each = sorted().each(db, |item| {
        seen.push(item.id);
        Ok(())
    });
    each.await.unwrap();
    assert_eq!(seen, [1, 2, 3, 4]);
    assert_eq!(items().sum(db, |i| i.price).await.unwrap(), Some(number("6.5")));
    assert_eq!(items().filter(|i| i.id > 9).max(db, |i| i.price).await.unwrap(), None);
}

#[test(MIGRATIONS)]
#[queries]
async fn links_and_subqueries(db: Db) {
    let db = &db;
    let two_up = items().filter(|i| i.above().above().label == "a").select(|i| i.id);
    assert_eq!(two_up.to_vec(db).await.unwrap(), [4]);
    let busy = items().filter(|i| i.below().any(|b| b.price > i.price)).select(|i| i.id);
    assert_eq!(busy.to_vec(db).await.unwrap(), [1]);
    let first = items().order_by(|i| i.id).select(|i| {
        (i.id, i.below().order_by_desc(|b| b.id).first(|b| b.label), i.below().sum(|b| b.price))
    });
    let first = first.to_vec(db).await.unwrap();
    assert_eq!(first[0], (1, None, Some(number("5.0"))));
    assert_eq!(first[1], (2, Some("b".to_owned()), Some(number("0"))));
    let dearest = items().totals().select(|t| t.max(|i| i.price)).as_value();
    let dearest = items().filter(|i| i.price == dearest).order_by(|i| i.id).select(|i| i.id);
    assert_eq!(dearest.to_vec(db).await.unwrap(), [2, 3]);

    // Links in a write become subqueries.
    let below_a = items().filter(|i| i.above().label == "a");
    let label = |i: Items| i.above().label.concat("!");
    assert_eq!(below_a.update(db, |i| [i.label.set(label(i))]).await.unwrap(), 2);
    let labels = items().order_by(|i| i.id).select(|i| i.label).to_vec(db).await.unwrap();
    assert_eq!(
        labels,
        [Some("a"), Some("a!"), Some("a!"), Some("b")].map(|l| l.map(str::to_owned))
    );
    let leaves = items().filter(|i| !i.below().exist() && i.above().label == "a!");
    assert_eq!(leaves.delete(db).await.unwrap(), 1);
}

#[test]
async fn without_migrations(db: Db) -> Result<()> {
    let name: String = sql("SELECT current_database()").one(&db).await?;
    assert!(name.starts_with("queria_test_"));
    Ok(())
}
