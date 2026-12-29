//! Forms of queries whose SQL Oracle is stricter about than others. These need the server that
//! `common` describes.

use queria_oracle::prelude::*;
use queria_oracle::{Migration, test};

const MIGRATIONS: &[Migration] = &[Migration {
    name: "V1__items.sql",
    sql: "CREATE TABLE items (
              id NUMBER(10) PRIMARY KEY, parent NUMBER(10) REFERENCES items(id),
              label VARCHAR2(20), price NUMBER NOT NULL
          );
          INSERT INTO items VALUES (1, NULL, 'a', 1.5);
          INSERT INTO items VALUES (2, 1, 'b', 2.5);
          INSERT INTO items VALUES (3, 1, NULL, 2.5);
          INSERT INTO items VALUES (4, 2, 'b', 0);",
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
    assert_eq!(first[0], (1, None, Some(number("5"))));
    assert_eq!(first[1], (2, Some("b".to_owned()), Some(number("0"))));
    let dearest = items().totals().select(|t| t.max(|i| i.price)).as_value();
    let dearest = items().filter(|i| i.price == dearest).order_by(|i| i.id).select(|i| i.id);
    assert_eq!(dearest.to_vec(db).await.unwrap(), [2, 3]);

    // Links in a write become subqueries.
    let below_a = items().filter(|i| i.above().label == "a");
    let label = |i: Items| i.above().label.concat("!");
    assert_eq!(below_a.update(db, |i| [i.label.set(label(i))]).await.unwrap(), 2);
    let labels = items().order_by(|i| i.id).select(|i| i.label).to_vec(db).await.unwrap();
    // In Oracle a NULL adds nothing to a text.
    assert_eq!(
        labels,
        [Some("a"), Some("a!"), Some("a!"), Some("b")].map(|l| l.map(str::to_owned))
    );
    let leaves = items().filter(|i| !i.below().exist() && i.above().label == "a!");
    assert_eq!(leaves.delete(db).await.unwrap(), 1);
}

/// What a list, a limit and a lock need in Oracle.
#[test(MIGRATIONS)]
#[queries]
async fn long_lists_and_locked_slices(db: Db) {
    let db = &db;
    let ids = async |query: Query<Items>| query.select(|i| i.id).to_vec(db).await.unwrap();
    let sorted = || items().order_by(|i| i.id);
    for length in [999, 1000, 1001, 2500, 100_000] {
        let list: Vec<i64> = (3..3 + length).collect();
        assert_eq!(ids(sorted().filter(|i| i.id.is_in(&list))).await, [3, 4], "{length}");
        let without = sorted().filter(|i| !i.id.is_in(&list) && i.id != 2);
        assert_eq!(ids(without).await, [1], "{length}");
    }
    db.write(async |tx| {
        let priced = || sorted().filter(|i| i.price > number("1") || i.label == "a");
        let some = priced().skip(1).take(1).for_update().to_vec(&tx).await?;
        assert_eq!(some.iter().map(|i| i.id).collect::<Vec<_>>(), [2]);
        let one = items().filter(|i| i.id == 3).for_update().one(&tx).await?;
        assert_eq!(one.id, 3);
        let up = items().filter(|i| i.above().label == "b").for_update().first(&tx).await?;
        assert_eq!(up.unwrap().id, 4);
        let two = priced().take(2).for_update().one(&tx).await;
        assert!(matches!(two, Err(queria_oracle::Error::TooManyRows)));
        let joined = items().join(items(), |a, b| a.id == b.parent).select(|(a, b)| (a.id, b.id));
        assert_eq!(joined.clone().for_update().to_vec(&tx).await?.len(), 3);
        let error = joined.for_update().first(&tx).await.unwrap_err().to_string();
        assert!(error.contains("can't lock the rows of a join together with `take`"), "{error}");
        Ok(())
    })
    .await
    .unwrap();
}

/// A text that is empty is NULL in Oracle.
#[test(MIGRATIONS)]
#[queries]
async fn empty_texts(db: Db) {
    let db = &db;
    let first = || items().filter(|i| i.id == 1);
    let refused = |e: queria_oracle::Error| assert!(e.to_string().contains("as NULL"), "{e}");
    refused(first().update(db, |i| [i.label.set("")]).await.unwrap_err());
    let added = insert!(Item { id, label: "", price: number("1") } for id in 10..12);
    refused(added.run(db).await.unwrap_err());
    let upserted = upsert!(Item { id: 1, label: "", price: number("1") });
    refused(upserted.run(db).await.unwrap_err());
    refused(items().filter(|i| i.label == "").count(db).await.unwrap_err());
    refused(items().filter(|i| i.label.is_in(["a", ""])).count(db).await.unwrap_err());
    assert_eq!(items().count(db).await.unwrap(), 4);

    // Every text contains an empty one, and what is left of a text can be empty.
    let count = async |query: Query<Items>| query.count(db).await.unwrap();
    assert_eq!(count(items().filter(|i| i.label.contains(""))).await, 3);
    assert_eq!(count(items().filter(|i| i.label.starts_with(""))).await, 3);
    assert_eq!(count(items().filter(|i| i.label.is_distinct_from(""))).await, 3);
    let left = items().order_by(|i| i.id).select(|i| {
        (
            i.label.coalesce("").trim(),
            i.label.replace("a", ""),
            i.label.coalesce("-").replace("-", ""),
        )
    });
    let left = left.to_vec(db).await.unwrap();
    assert_eq!(left[0], ("a".to_owned(), None, "a".to_owned()));
    assert_eq!(left[2], (String::new(), None, String::new()));
    // Handwritten SQL does what Oracle does.
    let found = sql("SELECT COUNT(*) FROM items WHERE label IS NULL OR label = :1").bind("");
    assert_eq!(found.one::<i64>(db).await.unwrap(), 1);
}

/// Two workers never get the same row, though a subquery sees the moment when it started.
#[test(MIGRATIONS)]
#[queries]
async fn workers_claim_different_rows(db: Db) {
    let open = || items().filter(|i| i.label != "taken").order_by(|i| i.id).take(1);
    let first = db.begin().await.unwrap();
    let taken = open().returning(|i| i.id).update(&first, |i| [i.label.set("taken")]);
    assert_eq!(taken.await.unwrap(), [1]);
    let second = {
        let db = db.clone();
        tokio::spawn(async move {
            let taken = open().returning(|i| i.id).update(&db, |i| [i.label.set("taken")]);
            taken.await.unwrap()
        })
    };
    let third = {
        let db = db.clone();
        tokio::spawn(async move {
            db.write(async |tx| Ok(open().for_update().one(&tx).await?.id)).await.unwrap()
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!second.is_finished() && !third.is_finished());
    first.commit().await.unwrap();
    let (second, third) = (second.await.unwrap(), third.await.unwrap());
    assert_eq!(second, [2]);
    assert!(third == 2 || third == 4, "{third}");
}

#[test]
async fn without_migrations(db: Db) -> Result<()> {
    let name: String = sql("SELECT USER FROM dual").one(&db).await?;
    assert!(name.starts_with("QUERIA_TEST_"));
    Ok(())
}
