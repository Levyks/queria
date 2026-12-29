//! Forms of queries whose SQL Oracle is stricter about than others. These need the server that
//! `common` describes.

mod common;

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

/// `take` and `skip` in a query inside another, where 11g has to write them in other ways.
#[test(MIGRATIONS)]
#[queries]
async fn slices_inside_a_query(db: Db) {
    let db = &db;
    let version = "SELECT version FROM product_component_version WHERE ROWNUM = 1";
    let old = sql(version).one::<String>(db).await.unwrap().starts_with("11.");
    let sorted = || items().order_by(|i| i.id);

    // The value of the first row, also if that is NULL or there is none.
    let first = sorted().select(|i| {
        (
            i.below().order_by_desc(|b| b.price).order_by(|b| b.id).first(|b| b.id),
            i.below().order_by(|b| b.label.asc().nulls_first()).first(|b| b.label),
            i.below()
                .order_by_desc(|b| b.above().price)
                .order_by_desc(|b| b.id)
                .first(|b| b.id > 2),
            i.below().first(|b| b.parent),
        )
    });
    let expected = [
        (Some(2), None, Some(true), Some(1)),
        (Some(4), Some("b".to_owned()), Some(true), Some(2)),
        (None, None, None, None),
        (None, None, None, None),
    ];
    assert_eq!(first.to_vec(db).await.unwrap(), expected);
    let below = |i: Items| items().filter(move |b| b.parent == i.id).order_by(|b| b.price);
    let least = sorted().select(|i| below(i).select(|b| b.price).distinct().take(1).as_value());
    let least = least.to_vec(db).await.unwrap();
    assert_eq!(least, [Some(number("2.5")), Some(number("0")), None, None]);
    // Each limit is a parameter of its own.
    let limits = sorted().filter(|i| {
        let one = |count: u64| items().filter(move |b| b.parent == i.id).take(count).is_not_empty();
        one(1) && !one(0) && i.id.is_in(items().take(4).select(|a| a.id))
    });
    let limits = limits.select(|i| (i.id, i.below().first(|b| b.parent))).take(9).to_vec(db).await;
    assert_eq!(limits.unwrap(), [(1, Some(1)), (2, Some(2))]);
    // One of two rows would be a guess.
    let several = sorted().select(|i| below(i).select(|b| b.id).take(2).as_value());
    let error = several.to_vec(db).await.unwrap_err().to_string();
    assert!(error.starts_with("ORA-01427"), "{error}");

    let ids = async |query: Query<Items>| query.select(|i| i.id).to_vec(db).await;
    assert_eq!(ids(sorted().filter(|i| below(i).take(1).is_not_empty())).await.unwrap(), [1, 2]);
    assert!(ids(sorted().filter(|i| below(i).take(0).is_not_empty())).await.unwrap().is_empty());
    // These don't use the query around them.
    let dearest = items().order_by_desc(|i| i.price).order_by(|i| i.id).skip(1).take(2);
    let dearest = sorted().filter(|i| i.id.is_in(dearest.select(|d| d.id)));
    assert_eq!(ids(dearest).await.unwrap(), [1, 3]);
    let beyond = |count: u64| sorted().filter(move |_| items().skip(count).is_not_empty());
    assert_eq!(ids(beyond(3)).await.unwrap().len(), 4);
    assert!(ids(beyond(4)).await.unwrap().is_empty());
    assert_eq!(items().skip(3).count(db).await.unwrap(), 1);
    assert!(items().order_by(|i| i.id).skip(1).take(2).exists(db).await.unwrap());
    assert_eq!(items().take(u64::MAX).count(db).await.unwrap(), 4);

    let second = ids(sorted().filter(|i| below(i).skip(1).is_not_empty())).await;
    let cheapest = below;
    let cheapest = sorted().filter(|i| i.id != cheapest(i).select(|b| b.id).take(1).as_value());
    assert_eq!(ids(cheapest).await.unwrap(), [1, 2]);
    match second {
        Ok(ids) => assert_eq!((ids, old), (vec![1], false)),
        Err(e) => assert!(old && e.to_string().contains("before Oracle 12.1"), "{e}"),
    }
}

/// Lists of more than a thousand values, of every type that they can have.
#[tokio::test(flavor = "multi_thread")]
#[queries]
async fn long_lists() {
    #[table("lots", cols = Lots)]
    #[derive(Clone, Debug, PartialEq)]
    struct Lot {
        #[key]
        id: i64,
        text: String,
        cost: rust_decimal::Decimal,
        ratio: f64,
        code: uuid::Uuid,
        day: jiff::civil::Date,
        at: jiff::civil::DateTime,
        seen: jiff::Timestamp,
    }
    let server = common::Server::new().await;
    let db = &server.db;
    let create =
        "CREATE TABLE lots (id NUMBER(9) PRIMARY KEY, text VARCHAR2(30) NOT NULL, cost NUMBER NOT NULL,
                  ratio BINARY_DOUBLE NOT NULL, code RAW(16) NOT NULL, day DATE NOT NULL,
                  at TIMESTAMP NOT NULL, seen TIMESTAMP WITH TIME ZONE NOT NULL)";
    sql(create).execute(db).await.unwrap();
    let start: jiff::civil::DateTime = "2026-01-01T00:00:00.25".parse().unwrap();
    let lot = |id: i64| Lot {
        id,
        // As spaces, quotes and other alphabets have to survive.
        text: format!(" 'é😀\"{id}\\ "),
        cost: rust_decimal::Decimal::new(id * 1001, 3),
        ratio: id as f64 / 8.0,
        code: uuid::Uuid::from_u128(id as u128),
        day: start.date().checked_add(jiff::Span::new().days(id % 5000)).unwrap(),
        at: start.checked_add(jiff::Span::new().minutes(id)).unwrap(),
        seen: jiff::Timestamp::from_second(id * 3600).unwrap(),
    };
    let rows: Vec<Lot> = (1..=4000).map(lot).collect();
    lots().insert(db, &rows).await.unwrap();
    let list: Vec<Lot> = (2001..=6000).map(lot).collect();
    let count = async |query: Query<Lots>| query.count(db).await.unwrap();
    macro_rules! both {
        ($column:ident, $inside:expr, $outside:expr) => {
            let values: Vec<_> = list.iter().map(|l| l.$column.clone()).collect();
            let name = stringify!($column);
            assert_eq!(count(lots().filter(|l| l.$column.is_in(&values))).await, $inside, "{name}");
            let without = lots().filter(|l| !l.$column.is_in(&values));
            assert_eq!(count(without).await, $outside, "not {name}");
        };
    }
    both!(id, 2000, 2000);
    both!(cost, 2000, 2000);
    both!(ratio, 2000, 2000);
    both!(code, 2000, 2000);
    both!(day, 3000, 1000);
    both!(at, 2000, 2000);
    both!(seen, 2000, 2000);
    both!(text, 2000, 2000);

    // More than one array holds, and with other dates in the first than in the last.
    let ids: Vec<i64> = (1001..=101_000).collect();
    assert_eq!(count(lots().filter(|l| l.id.is_in(&ids))).await, 3000);
    assert_eq!(count(lots().filter(|l| !l.id.is_in(&ids))).await, 1000);
    let whole = |id: i64| lot(id).at.with().subsec_nanosecond(0).build().unwrap();
    let times: Vec<_> = (1..40_000).map(whole).chain([lot(7).at]).collect();
    assert_eq!(count(lots().filter(|l| l.at.is_in(&times))).await, 1);
    server.end().await;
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
