//! Values that are right one at a time and must be right together: in lists, in groups, beside
//! computed ones, and in tables with triggers. See `common` for how to run them.

mod common;

use common::uses;
use queria_sqlserver::prelude::*;
use queria_sqlserver::{Error, Migration, test};
use rust_decimal::Decimal;

const MIGRATIONS: &[Migration] = &[Migration {
    name: "V1__amounts.sql",
    sql: "CREATE TABLE amounts (
              id INT PRIMARY KEY, exact DECIMAL(38, 18), code VARCHAR(20), price MONEY,
              ratio FLOAT, small DECIMAL(3, 1), at DATETIME2, other INT
          );",
}];

#[table("amounts")]
#[derive(Clone, Debug, PartialEq)]
struct Amount {
    #[key]
    id: i64,
    exact: Option<Decimal>,
    code: Option<String>,
    price: Option<Decimal>,
    ratio: Option<f64>,
    small: Option<Decimal>,
    at: Option<jiff::civil::DateTime>,
    other: Option<i64>,
}

fn number(text: &str) -> Decimal {
    text.parse().unwrap()
}

const TINY: &str = "0.000000000000000001";
const LARGE: &str = "10000000000000000000";

sql_fn!(fn now() -> jiff::civil::DateTime = "SYSUTCDATETIME()";);
sql_fn!(fn third() -> Decimal = "CAST(0.333333333333333333 AS DECIMAL(38, 18))";);

/// The server gives a column of several rows one type, which may have too few places.
#[test(MIGRATIONS)]
#[queries]
async fn rows_beside_computed_values(db: Db) {
    let db = &db;
    let exact = async |id: i64| {
        let one = amounts().filter(|a| a.id == id).select(|a| a.exact);
        one.one(db).await.unwrap().unwrap()
    };
    // Computed values are in another column.
    let list = [(1, number(TINY)), (2, number(LARGE)), (3, number("0.1"))];
    insert!(Amount { id: l.0, exact: l.1, at: now() } for l in list).run(db).await.unwrap();
    for (id, expected) in list {
        assert_eq!(exact(id).await, expected);
    }
    // In the same column.
    let list = [Some(number(TINY)), None, Some(number(LARGE))];
    let mut insert = insert!(Amount { id: 10, exact: third() });
    for (i, value) in list.into_iter().enumerate() {
        insert.push(|a| {
            let value = match value {
                Some(value) => a.exact.set(value),
                None => a.exact.set(third()),
            };
            [a.id.set(11 + i as i64), value]
        });
    }
    insert.run(db).await.unwrap();
    assert_eq!(exact(10).await, number("0.333333333333333333"));
    assert_eq!(exact(11).await, number(TINY));
    assert_eq!(exact(12).await, number("0.333333333333333333"));
    assert_eq!(exact(13).await, number(LARGE));
    // Text, times and floating point numbers beside computed ones.
    let codes = ["a", "ç"];
    let next = || amounts().totals().select(|t| t.max(|a| a.other)).as_value();
    insert!(Amount { id: 20 + i as i64, code: *c, ratio: 0.1, at: now(), other: next() }
        for (i, c) in codes.iter().enumerate())
    .run(db)
    .await
    .unwrap();
    let read = amounts().filter(|a| a.id >= 20).order_by(|a| a.id).select(|a| (a.code, a.ratio));
    let expected = codes.map(|c| (Some(c.to_owned()), Some(0.1)));
    assert_eq!(read.to_vec(db).await.unwrap(), expected);
}

#[test(MIGRATIONS)]
#[queries]
async fn money_with_a_trigger(db: Db) {
    #[table("amounts", cols = Floats)]
    #[derive(Clone, Debug, PartialEq)]
    struct Float {
        #[key]
        id: i64,
        price: Option<f64>,
    }
    let db = &db;
    let trigger = "CREATE TRIGGER t ON amounts AFTER INSERT, UPDATE AS SET NOCOUNT ON";
    sql(trigger).execute(db).await.unwrap();
    let add = |id: i64, price: &str| {
        insert!(Amount { id, price: number(price), exact: number("1.50") })
            .returning(|a| (a.price, a.exact, a.id))
    };
    for (id, price) in [(1, "12.3400"), (2, "-0.0001"), (3, "922337203685477.5807")] {
        let (read, exact, same) = add(id, price).one(db).await.unwrap();
        assert_eq!((read.unwrap().to_string().as_str(), same), (price, id));
        assert_eq!(exact, Some(number("1.5")));
    }
    let update = floats().filter(|a| a.id == 1).returning(|a| a.price);
    let read = update.update(db, |a| [a.price.set(2.5)]).await.unwrap();
    assert_eq!(read, [Some(2.5)]);
    assert_eq!(amounts().filter(|a| a.price.is_null()).count(db).await.unwrap(), 0);
}

/// Numbers with many places beside large ones.
#[test(MIGRATIONS)]
#[queries]
async fn decimals_in_lists(db: Db) {
    let db = &db;
    let third = Decimal::ONE / number("3");
    assert_eq!(third.scale(), 28);
    let list = [(1, third), (2, number("12345678901.5")), (3, third), (4, number(LARGE))];
    upsert!(Amount { id: l.0, exact: l.1 } for l in list).run(db).await.unwrap();
    upsert!(Amount { id: l.0, exact: l.1 } for l in list).run(db).await.unwrap();
    let ignored = insert!(Amount { id: l.0 + 4, exact: l.1 } for l in list).or_ignore();
    assert_eq!(ignored.returning(|a| a.id).to_vec(db).await.unwrap(), [5, 6, 7, 8]);
    let stored = amounts().order_by(|a| a.id).select(|a| a.exact).to_vec(db).await.unwrap();
    let rounded = third.round_dp(18);
    let expected = [rounded, number("12345678901.5"), rounded, number(LARGE)];
    assert_eq!(stored, [expected, expected].concat().into_iter().map(Some).collect::<Vec<_>>());

    for more in [3, 100, 3000] {
        let long: Vec<_> = (0..more)
            .map(|i| if i % 2 == 0 { third + Decimal::from(i) / number("7") } else { i.into() })
            .chain([number(LARGE), number("12345678901.50"), rounded])
            .collect();
        let found = amounts().filter(|a| a.exact.is_in(&long));
        assert_eq!(found.count(db).await.unwrap(), 8, "{more}");
        let others = amounts().filter(|a| !a.exact.is_in(&long));
        assert_eq!(others.count(db).await.unwrap(), 0, "{more}");
    }
}

/// Numbers so small that they have fewer digits.
#[test(MIGRATIONS)]
#[queries]
async fn the_smallest_numbers(db: Db) {
    let db = &db;
    let tiny = 5e-324;
    insert!(Amount { id: 1, ratio: tiny }).run(db).await.unwrap();
    assert_eq!(amounts().select(|a| a.ratio).one(db).await.unwrap(), Some(tiny));
    let several = insert!(Amount { id, ratio: tiny } for id in 2..4).run(db).await;
    assert!(several.unwrap_err().to_string().contains("too small"));
    let smallest = [f64::MIN_POSITIVE, -f64::MIN_POSITIVE, 0.0, f64::MAX];
    insert!(Amount { id: 10 + i as i64, ratio: r } for (i, r) in smallest.into_iter().enumerate())
        .run(db)
        .await
        .unwrap();
    let read = amounts().filter(|a| a.id >= 10).order_by(|a| a.id).select(|a| a.ratio);
    assert_eq!(read.to_vec(db).await.unwrap(), smallest.map(Some));
}

#[test(MIGRATIONS)]
#[queries]
async fn groups_by_conditions(db: Db) {
    let db = &db;
    let list = [(1, None), (2, None), (3, Some(1)), (4, Some(5)), (5, Some(6)), (6, Some(7))];
    insert!(Amount { id: l.0, other: l.1 } for l in list).run(db).await.unwrap();
    let by_id = amounts().group_by(|a| a.id > 1).select(|g| (g.key.clone(), g.count()));
    let mut by_id = by_id.to_vec(db).await.unwrap();
    by_id.sort_unstable();
    assert_eq!(by_id, [(false, 1), (true, 5)]);
    // NULL is a group of its own. In a result it reads as false, like everywhere.
    let large = || amounts().group_by(|a| a.other > 4);
    let mut found = large().select(|g| (g.key.clone(), g.count())).to_vec(db).await.unwrap();
    found.sort_unstable();
    assert_eq!(found, [(false, 1), (false, 2), (true, 3)]);
    let filled = large().select(|g| (g.key.clone().nullable().coalesce(true), g.count()));
    let mut found = filled.to_vec(db).await.unwrap();
    found.sort_unstable();
    assert_eq!(found, [(false, 1), (true, 2), (true, 3)]);
    let only = large().having(|g| g.key.clone()).select(|g| g.count());
    assert_eq!(only.to_vec(db).await.unwrap(), [3]);
    let not = large().having(|g| !g.key.clone()).select(|g| g.count());
    assert_eq!(not.to_vec(db).await.unwrap(), [1]);
    let sorted = large().order_by_desc(|g| g.key.clone()).select(|g| g.count());
    assert_eq!(sorted.to_vec(db).await.unwrap(), [3, 1, 2]);
    let chosen = large().select(|g| (case(g.key.clone(), 1).otherwise(0), g.count()));
    assert_eq!(chosen.to_vec(db).await.unwrap().iter().map(|c| c.0).sum::<i64>(), 1);
    // Also a condition that is part of a key, and one with a long list.
    let long: Vec<i64> = (4..200).collect();
    let several = amounts().group_by(|a| (a.id.is_in(&long), a.other.is_null()));
    let several = several.select(|g| (g.key.0.clone(), g.key.1.clone(), g.count()));
    let mut several = several.to_vec(db).await.unwrap();
    several.sort_unstable();
    assert_eq!(several, [(false, false, 1), (false, true, 2), (true, false, 3)]);
    let counted = amounts().totals().select(|t| t.count_where(|a| a.id.is_in(&long)));
    assert_eq!(counted.one(db).await.unwrap(), 3);
    // The same condition in places where its list is written differently.
    let mut same = None;
    let kept = amounts().filter(|a| {
        let listed = a.id.is_in(&long);
        same = Some(listed.clone());
        listed
    });
    let listed = same.unwrap();
    let both = kept.group_by(|_| listed.clone());
    let both = both.select(|g| (g.key.clone(), g.count_where(|_| listed.clone())));
    assert_eq!(both.to_vec(db).await.unwrap(), [(true, 3)]);
}

/// What the server can't do with a query is told before it is asked.
#[test(MIGRATIONS)]
#[queries]
async fn queries_inside_of_aggregates(db: Db) {
    let db = &db;
    let largest = || amounts().totals().select(|t| t.max(|a| a.other)).as_value();
    let sum = amounts().totals().select(|t| t.count_where(|a| a.other == largest()));
    let message = sum.one(db).await.unwrap_err().to_string();
    assert!(message.contains("can't have a query in it"), "{message}");
    let key = amounts().group_by(|a| a.other == largest()).select(|g| g.count());
    let message = key.to_vec(db).await.unwrap_err().to_string();
    assert!(message.contains("can't have a query in it"), "{message}");
}

#[test(MIGRATIONS)]
#[queries]
async fn sorting_twice(db: Db) {
    let db = &db;
    let list = [(1, None), (2, Some(4)), (3, Some(4)), (4, Some(3))];
    insert!(Amount { id: l.0, other: l.1 } for l in list).run(db).await.unwrap();
    let ids = async |query: Query<Amounts>| query.select(|a| a.id).to_vec(db).await.unwrap();
    assert_eq!(ids(amounts().order_by(|a| (a.id.desc(), a.id))).await, [4, 3, 2, 1]);
    let nulls = |a: Amounts| (a.other.asc().nulls_last(), a.other.desc(), a.id.desc(), a.id);
    assert_eq!(ids(amounts().order_by(nulls)).await, [4, 3, 2, 1]);
    let link = amounts().order_by(|a| (a.other.desc(), a.id)).order_by(|a| a.id);
    assert_eq!(link.count(db).await.unwrap(), 4);

    let different = || amounts().order_by(|a| a.other.asc().nulls_last()).select(|a| a.other);
    let expected = [Some(3), Some(4), None];
    assert_eq!(different().distinct().to_vec(db).await.unwrap(), expected);
    assert_eq!(different().distinct().take(2).to_vec(db).await.unwrap(), expected[..2]);
    assert_eq!(different().distinct().skip(1).to_vec(db).await.unwrap(), expected[1..]);
    let within = || different().distinct().take(2);
    assert_eq!(within().count(db).await.unwrap(), 2);
    let keys = amounts().order_by(|a| a.id.asc().nulls_last()).select(|a| a.id);
    let inner = amounts().filter(|a| a.id.is_in(keys.distinct().take(2))).count(db).await;
    assert!(inner.unwrap_err().to_string().contains("`distinct`"));
}

/// A unique key has at most one NULL, unlike in other databases.
#[test]
#[queries]
async fn upserts_on_null(db: Db) {
    #[table("places")]
    #[derive(Clone, Debug, PartialEq)]
    struct Place {
        #[key]
        #[generated]
        id: i64,
        code: Option<String>,
        region: String,
        name: String,
    }
    let db = &db;
    let create = "CREATE TABLE places (id INT IDENTITY PRIMARY KEY, code VARCHAR(20),
            region VARCHAR(20) NOT NULL, name VARCHAR(200) NOT NULL, UNIQUE (code, region));
        INSERT INTO places SELECT CONCAT('C', n), 'eu', REPLICATE('x', 200) FROM
            (SELECT TOP (20000) ROW_NUMBER() OVER (ORDER BY a.object_id) AS n
             FROM sys.all_columns a CROSS JOIN sys.all_columns b) x";
    sql(create).execute(db).await.unwrap();
    let upsert = |code: Option<&str>, name: &'static str| {
        upsert!(Place { code: code.map(str::to_owned), region: "eu", name })
            .on(|p| (p.code, p.region))
    };
    for name in ["a", "b"] {
        upsert(None, name).run(db).await.unwrap();
        upsert(Some("C7"), name).run(db).await.unwrap();
    }
    assert_eq!(places().count(db).await.unwrap(), 20_001);
    let nulls = places().filter(|p| p.code.is_null()).select(|p| p.name);
    assert_eq!(nulls.one(db).await.unwrap(), "b");
    // Without reading the whole table.
    let (scans, seeks) = uses(db, "places").await;
    upsert(None, "c").run(db).await.unwrap();
    upsert(Some("C7"), "c").run(db).await.unwrap();
    assert_eq!(uses(db, "places").await, (scans, seeks + 2));
}

/// An upsert is about one row. Where its columns aren't unique, as with NULL in a filtered
/// index, it must not overwrite several.
#[test(MIGRATIONS)]
#[queries]
async fn upserts_that_find_several_rows(db: Db) {
    let db = &db;
    let index = "CREATE UNIQUE INDEX codes ON amounts (code) WHERE code IS NOT NULL";
    sql(index).execute(db).await.unwrap();
    insert!(Amount { id, other: id } for id in 1..=3).run(db).await.unwrap();
    let upsert = |ids: std::ops::Range<i64>| {
        upsert!(Amount { id, code: None, other: 0 } for id in ids).on(|a| a.code)
    };
    let refused = |error: Error| assert!(error.to_string().contains("several rows"), "{error}");
    refused(upsert(9..10).run(db).await.unwrap_err());
    refused(upsert(9..12).run(db).await.unwrap_err());
    let nested = db.write(async |tx| {
        let part = tx.nested(async |tx| upsert(9..10).run(&tx).await).await;
        refused(part.unwrap_err());
        amounts().filter(|a| a.id == 3).update(&tx, |a| [a.other.set(33)]).await
    });
    assert_eq!(nested.await.unwrap(), 1);
    let kept = amounts().order_by(|a| a.id).select(|a| (a.id, a.other)).to_vec(db).await.unwrap();
    assert_eq!(kept, [(1, Some(1)), (2, Some(2)), (3, Some(33))]);
}

#[test(MIGRATIONS)]
#[queries]
async fn rounding_into_a_new_digit(db: Db) {
    let db = &db;
    let list = [(1, "99.9", "99999999999999999.999999999999999999"), (2, "-99.9", TINY)];
    insert!(Amount { id: l.0, small: number(l.1) } for l in list).run(db).await.unwrap();
    let fill = "UPDATE amounts SET exact = CASE id WHEN 1 THEN
        99999999999999999999.999999999999999999 ELSE 0.000000000000000001 END, price = 99.9999";
    sql(fill).execute(db).await.unwrap();
    let rounded = amounts().order_by(|a| a.id).select(|a| {
        (a.small.round(0).to_text(), a.price.round(2).to_text(), a.exact.round(18).to_text())
    });
    let rounded = rounded.to_vec(db).await.unwrap();
    let text = |row: &(Option<String>, Option<String>, Option<String>)| {
        [&row.0, &row.1].map(|text| text.as_deref().unwrap().parse::<Decimal>().unwrap())
    };
    assert_eq!(text(&rounded[0]), [number("100"), number("100")]);
    assert_eq!(text(&rounded[1]), [number("-100"), number("100")]);
    assert_eq!(rounded[0].2.as_deref(), Some("99999999999999999999.999999999999999999"));
    assert_eq!(rounded[1].2.as_deref(), Some(TINY));
    // Every place of the longest numbers.
    for (ty, value) in [
        ("DECIMAL(38, 38)", "0.12345678901234567890123456789012345678"),
        ("DECIMAL(38, 37)", "9.1234567890123456789012345678901234567"),
        ("DECIMAL(38, 0)", "99999999999999999999999999999999999999"),
    ] {
        let sum = format!(
            "SELECT CAST(ROUND(x + CAST(0 AS DECIMAL(1, 1)), 38) AS VARCHAR(50)) \
                           FROM (SELECT CAST('{value}' AS {ty}) AS x) t"
        );
        assert_eq!(sql(sum).one::<String>(db).await.unwrap(), value);
    }
}
