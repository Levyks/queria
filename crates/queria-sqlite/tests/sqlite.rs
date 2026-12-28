//! What is particular to SQLite.

mod files;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use jiff::civil::{Date, DateTime, Time, date};
use queria_sqlite::prelude::*;
use queria_sqlite::{Error, ErrorKind, Migration, rusqlite, test};
use serde_json::json;

const MIGRATIONS: &[Migration] = &[Migration {
    name: "V1__samples.sql",
    sql: "CREATE TABLE owners (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
          CREATE TABLE samples (
              id UUID PRIMARY KEY DEFAULT (lower(hex(randomblob(4)) || '-' || hex(randomblob(2)) ||
                  '-4' || substr(hex(randomblob(2)), 2) || '-8' || substr(hex(randomblob(2)), 2) ||
                  '-' || hex(randomblob(6)))),
              owner INTEGER REFERENCES owners,
              label TEXT NOT NULL,
              cost DECIMAL(12, 3),
              ratio REAL,
              raw BLOB,
              meta JSON,
              seen TIMESTAMP,
              at DATETIME,
              day DATE,
              clock TIME,
              ok BOOLEAN NOT NULL DEFAULT FALSE CONSTRAINT flag CHECK (ok IN (0, 1)),
              twice INTEGER GENERATED ALWAYS AS (length(label) * 2) STORED,
              UNIQUE (owner, label)
          );
          CREATE TABLE pairs (a TEXT, b INTEGER, n INTEGER NOT NULL, PRIMARY KEY (a, b))
              STRICT, WITHOUT ROWID;
          CREATE VIEW labels AS SELECT label, COUNT(*) AS n FROM samples GROUP BY label;",
}];

#[table("owners")]
#[derive(Clone, Debug, PartialEq)]
struct Owner {
    #[key]
    #[default]
    id: i64,
    name: String,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Meta {
    level: i64,
}

#[table("samples")]
#[derive(Clone, Debug, PartialEq)]
struct Sample {
    #[key]
    #[default]
    id: uuid::Uuid,
    #[belongs_to(Owner, one = owned_by)]
    owner: Option<i64>,
    label: String,
    cost: Option<rust_decimal::Decimal>,
    ratio: Option<f64>,
    raw: Option<Vec<u8>>,
    meta: Option<Json<Meta>>,
    seen: Option<jiff::Timestamp>,
    at: Option<DateTime>,
    day: Option<Date>,
    clock: Option<Time>,
    #[default]
    ok: bool,
    #[generated]
    twice: Option<i64>,
}

#[table("pairs")]
#[derive(Clone, Debug, PartialEq)]
struct Pair {
    #[key]
    a: String,
    #[key]
    b: i64,
    n: i64,
}

#[table("labels")]
#[derive(Clone, Debug, PartialEq)]
struct Label {
    label: String,
    n: i64,
}

fn sample(id: u128) -> Sample {
    Sample {
        id: uuid::Uuid::from_u128(id),
        owner: None,
        label: "ção % _ \\".into(),
        cost: Some("-123456789.125".parse().unwrap()),
        ratio: Some(0.1),
        raw: Some(vec![0, 255, 10]),
        meta: Some(Json(Meta { level: 3 })),
        seen: Some("2026-03-05T10:30:15.250001Z".parse().unwrap()),
        at: Some(date(2024, 1, 31).at(23, 59, 59, 999_999_000)),
        day: Some(date(1969, 12, 31)),
        clock: Some(Time::new(23, 59, 59, 500_000_000).unwrap()),
        ok: true,
        twice: Some(18),
    }
}

#[test(MIGRATIONS)]
#[queries]
fn types(db: Db) {
    db.check_schema(&[Owner::TABLE, Sample::TABLE, Pair::TABLE, Label::TABLE]).unwrap();
    let full = sample(1);
    samples().insert(&db, [&full]).unwrap();
    let one = || samples().filter(|s| s.id == uuid::Uuid::from_u128(1));
    assert_eq!(one().one(&db).unwrap(), full);
    // Each value finds itself, so what is stored has one form.
    let found = samples().filter(|s| {
        s.cost == "-123456789.125".parse::<rust_decimal::Decimal>().unwrap()
            && s.ratio == 0.1
            && s.seen == full.seen.unwrap()
            && s.at == full.at.unwrap()
            && s.day == full.day.unwrap()
            && s.clock == full.clock.unwrap()
            && s.raw == vec![0, 255, 10]
            && s.ok
    });
    assert_eq!(found.count(&db).unwrap(), 1);

    // Keys that the database makes.
    let id = insert!(Sample { label: "x" }).id(&db).unwrap();
    assert_eq!(id.to_string().len(), 36);
    assert_eq!(insert!(Owner { name: "ann" }).id(&db).unwrap(), 1);
    assert_eq!(insert!(Owner { id: 7, name: "bob" }).id(&db).unwrap(), 7);
    let views = labels().filter(|l| l.label == "x").one(&db).unwrap();
    assert_eq!(views.n, 1);

    // What SQLite can't keep is an error, not another value.
    let refused = |insert: Result<u64>| insert.unwrap_err().to_string();
    let long: rust_decimal::Decimal = "1234567890123456.7".parse().unwrap();
    assert!(refused(insert!(Sample { label: "y", cost: long }).run(&db)).contains("all digits"));
    let large = sql("SELECT ?").bind(u64::MAX).one::<i64>(&db).unwrap_err().to_string();
    assert!(large.contains("no numbers as large"), "{large}");
    let array = sql("SELECT ?").bind(vec![1_i64]).one::<i64>(&db).unwrap_err().to_string();
    assert!(array.contains("no arrays"), "{array}");
    let missing = sql("SELECT ? + ?").bind(1).one::<i64>(&db).unwrap_err().to_string();
    assert!(missing.contains("has 2 parameters, and 1 values were bound"), "{missing}");

    // Dates that other programs wrote.
    let read = |text: &str| sql("SELECT ?").bind(text).one::<jiff::Timestamp>(&db);
    assert_eq!(read("2026-03-05T07:30:15-03:00").unwrap().to_string(), "2026-03-05T10:30:15Z");
    assert!(read("yesterday").is_err());
    let now: jiff::Timestamp = sql("SELECT CURRENT_TIMESTAMP").one(&db).unwrap();
    assert!(now.duration_until(jiff::Timestamp::now()).as_secs() < 60);
}

#[test(MIGRATIONS)]
#[queries]
fn functions(db: Db) {
    samples().insert(&db, [&sample(1)]).unwrap();
    macro_rules! get {
        ($f:expr) => {
            samples().select($f).one(&db).unwrap()
        };
    }
    let end = date(2024, 2, 29).at(23, 59, 59, 999_999_000);
    assert_eq!(get!(|s| s.at.add_months(1)), Some(end));
    assert_eq!(get!(|s| s.at.add_days(1).second()), Some(59));
    let next = date(2024, 2, 1).at(0, 0, 0, 999_999_000);
    assert_eq!(get!(|s| s.at.add_seconds(1)), Some(next));
    assert_eq!(get!(|s| s.at.start_of_year()), Some(date(2024, 1, 1).at(0, 0, 0, 0)));
    let later = date(2024, 2, 1).at(0, 0, 1, 0);
    assert_eq!(get!(|s| s.at.seconds_since(later)), Some(-1));
    assert_eq!(get!(|s| (s.day.add_days(1), s.day.start_of_month())).0, Some(date(1970, 1, 1)));
    assert_eq!(get!(|s| (s.day.add_months(2), s.day.hour())), (Some(date(1970, 2, 28)), Some(0)));
    assert_eq!(get!(|s| s.day.seconds_since(date(1969, 12, 30))), Some(86_400));
    assert_eq!(get!(|s| s.seen.start_of_day()).unwrap().to_string(), "2026-03-05T00:00:00Z");
    assert_eq!(get!(|s| (s.ratio.floor(), s.ratio.ceil())), (Some(0.0), Some(1.0)));
    let numbers =
        get!(|s| (s.cost.floor(), s.cost.round(1), (-s.ratio).floor(), s.ratio.to_text()));
    assert_eq!(numbers.0.unwrap().to_string(), "-123456790");
    assert_eq!(numbers.1.unwrap().to_string(), "-123456789.1");
    assert_eq!((numbers.2, numbers.3.as_deref()), (Some(-1.0), Some("0.1")));
    assert_eq!(get!(|s| (s.ratio * 75.0).remainder(2.0)), Some(1.5));

    let texts = get!(|s| (
        s.label.contains("% _"),
        s.label.contains("%_"),
        s.label.starts_with("ção "),
        s.label.starts_with("Ç"),
        s.label.starts_with(""),
        s.label.ends_with("\\"),
        s.label.ends_with("x ção % _ \\"),
        s.label.ends_with("")
    ));
    assert_eq!(texts, (true, false, true, false, true, true, false, true));
    let more = get!(|s| (
        s.label.contains_ignore_case("% _"),
        s.label.contains_ignore_case("x_"),
        s.label.glob("*[%] _*"),
        s.meta.get_text("level"),
        s.meta.has_key("nothing"),
        s.meta.get("level")
    ));
    assert_eq!((more.0, more.1, more.2), (true, false, true));
    assert_eq!((more.3.as_deref(), more.4, more.5), (Some("3"), false, Some(json!(3))));
    insert!(Owner { name: "Ann" }).run(&db).unwrap();
    let found = |f: fn(Owners) -> Cond| owners().filter(f).count(&db).unwrap();
    assert_eq!(found(|o| o.name.eq_ignore_case("ANN")), 1);
    assert_eq!(found(|o| o.name.starts_with_ignore_case("aN")), 1);
    assert_eq!(found(|o| o.name.contains("nN")), 0);
    // A search in NULL finds nothing, also in a result.
    let nothing = samples().select(|s| {
        let none = s.meta.get_text("x");
        (none.contains("a"), none.contains_ignore_case("a"), none.eq_ignore_case("a"))
    });
    assert_eq!(nothing.one(&db).unwrap(), (false, false, false));
    // An `OR` in handwritten SQL stays in its place.
    let both = samples().filter(|s| s.label == "no" && either(s.label, s.label));
    assert_eq!(both.count(&db).unwrap(), 0);
}

sql_fn! {
    fn either(a: String, b: String) -> bool = "{0} = {1} OR 1 = 1";
}

/// Any name is a name, and never a path.
#[test]
#[queries]
fn json(db: Db) {
    #[table("docs")]
    #[derive(Clone, Debug, PartialEq)]
    struct Doc {
        #[key]
        id: i64,
        body: Json<serde_json::Value>,
    }
    sql("CREATE TABLE docs (id INTEGER PRIMARY KEY, body JSON NOT NULL)").execute(&db).unwrap();
    let names = [
        "a",
        "a.b",
        "$",
        "$id",
        "",
        "[0]",
        "0",
        "a\"b",
        "back\\s",
        "with space",
        "ção",
        "\n",
        "'",
        "\u{1}",
    ];
    let object: serde_json::Map<_, _> =
        names.iter().enumerate().map(|(i, name)| ((*name).to_owned(), json!(i))).collect();
    let bodies = [
        json!(object),
        json!(5),
        json!(1.5),
        json!("text"),
        json!(null),
        json!(true),
        json!([1]),
        json!({"yes": true, "no": false, "null": null, "in": {"x": 1}}),
    ];
    for (id, body) in (0..).zip(&bodies) {
        insert!(Doc { id, body: Json(body.clone()) }).run(&db).unwrap();
        assert_eq!(docs().filter(|d| d.id == id).one(&db).unwrap().body.0, *body);
    }
    let first = docs().filter(|d| d.id == 0);
    for (i, name) in names.iter().enumerate() {
        let got = first.clone().select(|d| (d.body.get(*name), d.body.has_key(*name)));
        assert_eq!(got.one(&db).unwrap(), (Some(json!(i)), true), "{name:?}");
    }
    let last = docs().filter(|d| d.id == 7).select(|d| {
        (
            d.body.get_text("yes"),
            d.body.get_text("no"),
            d.body.get_text("null"),
            d.body.has_key("null"),
        )
    });
    let text = |text: &str| Some(text.to_owned());
    assert_eq!(last.one(&db).unwrap(), (text("true"), text("false"), None, true));
    let missing =
        docs().select(|d| (d.body.has_key("x"), d.body.get_text("in"))).to_vec(&db).unwrap();
    assert_eq!(missing[1], (false, None));
    assert_eq!(missing[7], (false, text("{\"x\":1}")));
}

#[test(MIGRATIONS)]
#[queries]
fn returning_and_upserts(db: Db) {
    let owner = insert!(Owner { name: "ann" }).id(&db).unwrap();
    let made = insert!(Sample { label: l, owner } for l in ["a", "b", "c"])
        .returning(|s| (s.label, s.twice, s.owned_by().name));
    let made = made.to_vec(&db).unwrap();
    let ann = || Some("ann".to_owned());
    assert_eq!(made[1], ("b".to_owned(), Some(2), ann()));
    assert_eq!(made.len(), 3);
    // The two that sort last, as they are afterwards.
    let changed = samples()
        .filter(|s| s.owned_by().name == "ann")
        .order_by_desc(|s| s.label)
        .take(2)
        .returning(|s| (s.label, s.ratio, s.owned_by().name))
        .update(&db, |s| [s.ratio.set(2.5), s.label.set(s.label.concat("!"))]);
    let mut changed = changed.unwrap();
    changed.sort_by(|x, y| x.0.cmp(&y.0));
    let row = |label: &str| (label.to_owned(), Some(2.5), ann());
    assert_eq!(changed, [row("b!"), row("c!")]);
    let gone = samples().order_by(|s| s.label).skip(1).take(1).returning(|s| s.label);
    assert_eq!(gone.delete(&db).unwrap(), ["b!"]);

    let put = |ratio: f64| {
        upsert!(Sample { label: "a", owner, ratio, ok: true } keep ok)
            .on(|s| (s.owner, s.label))
            .run(&db)
    };
    put(1.0).unwrap();
    put(9.0).unwrap();
    let row = samples().filter(|s| s.label == "a").one(&db).unwrap();
    assert_eq!((row.ratio, row.ok), (Some(9.0), false));
    let error = upsert!(Sample { label: "a", owner }).run(&db).unwrap_err().to_string();
    assert!(error.contains(".on(|t| t.column)"), "{error}");

    // A key of two columns.
    let list = [("x", 1), ("x", 2), ("y", 1)];
    insert!(Pair { a: p.0, b: p.1, n: 0 } for p in list).run(&db).unwrap();
    let first = pairs().order_by(|p| (p.a, p.b)).take(2);
    assert_eq!(first.update(&db, |p| [p.n.set(p.b * 10)]).unwrap(), 2);
    assert_eq!(pairs().select(|p| p.n).to_vec(&db).unwrap(), [10, 20, 0]);
    // Without a limit, and a list too long to be padded.
    assert_eq!(pairs().take(u64::MAX).to_vec(&db).unwrap().len(), 3);
    for count in [20_000, 32_766] {
        let numbers: Vec<i64> = (0..count).collect();
        let found = pairs().filter(|p| p.b.is_in(&numbers)).count(&db);
        assert_eq!(found.unwrap(), 3);
    }
    // The same key twice in one list: the last one wins, as in a loop.
    upsert!(Pair { a: "z", b: 1, n } for n in [1, 2]).run(&db).unwrap();
    assert_eq!(pairs().filter(|p| p.a == "z").one(&db).unwrap().n, 2);
}

#[test(MIGRATIONS)]
fn errors(db: Db) {
    let kind = |result: Result<u64>| match result.unwrap_err() {
        Error::Database(e) => e.kind,
        other => panic!("{other:?}"),
    };
    insert!(Owner { id: 1, name: "ann" }).run(&db).unwrap();
    let twice = insert!(Owner { id: 1, name: "bob" }).run(&db).unwrap_err();
    assert!(twice.is_unique_violation() && twice.violates("PRIMARY"), "{twice:?}");
    let name = insert!(Owner { name: "ann" }).run(&db).unwrap_err();
    assert!(name.is_unique_violation() && name.violates("name"), "{name:?}");
    let none: Option<String> = None;
    let missing = sql("INSERT INTO owners (name) VALUES (?)").bind(none).execute(&db);
    assert!(matches!(kind(missing), ErrorKind::NotNull(c) if c.name.as_deref() == Some("name")));
    let orphan = insert!(Sample { label: "x", owner: 99 }).run(&db);
    assert!(matches!(kind(orphan), ErrorKind::ForeignKey(_)));
    sql("CREATE TABLE kept (o INTEGER REFERENCES owners ON DELETE RESTRICT);
         CREATE TABLE plain (id INTEGER PRIMARY KEY, n INT DEFAULT 3)")
    .execute(&db)
    .unwrap();
    sql("INSERT INTO kept VALUES (1)").execute(&db).unwrap();
    let restricted = owners().filter(|o| o.id.eq(1)).delete(&db);
    assert!(matches!(kind(restricted), ErrorKind::ForeignKey(_)));
    let check = sql("INSERT INTO samples (label, ok) VALUES ('x', 2)").execute(&db);
    assert!(matches!(kind(check), ErrorKind::Check(c) if c.name.as_deref() == Some("flag")));
}

/// Going on after an error that made SQLite give up the transaction would save the rest.
#[test(MIGRATIONS)]
fn a_transaction_that_sqlite_ended(db: Db) {
    let result = db.write(|tx| {
        insert!(Owner { name: "a" }).run(tx)?;
        let clash = "INSERT OR ROLLBACK INTO owners (name) VALUES ('a')";
        assert!(sql(clash).execute(tx).is_err());
        insert!(Owner { name: "b" }).run(tx)
    });
    assert!(result.unwrap_err().to_string().contains("this transaction ended early"));
    assert_eq!(owners().count(&db).unwrap(), 0);
}

#[test(MIGRATIONS)]
fn waiting_for_oneself(memory: Db) {
    let message = |result: Result<i64>| result.unwrap_err().to_string();
    let inside = memory.read(|_| owners().count(&memory));
    assert!(message(inside).contains("single connection"));
    let file = Db::open(files::new("oneself")).unwrap();
    file.migrate(MIGRATIONS).unwrap();
    file.write(|tx| {
        insert!(Owner { name: "a" }).run(tx)?;
        // Reading beside it is fine, and doesn't see it yet.
        assert_eq!(owners().count(&file)?, 0);
        let beside = insert!(Owner { name: "b" }).run(&file).unwrap_err().to_string();
        assert!(beside.contains("use its `tx`"), "{beside}");
        Ok(())
    })
    .unwrap();
    // The connections came back.
    assert_eq!(owners().count(&file).unwrap(), 1);
    assert_eq!(owners().count(&memory).unwrap(), 0);
    let nested =
        owners().each(&file, |o| insert!(Owner { name: o.name + "!" }).run(&file).map(drop));
    nested.unwrap();
    assert_eq!(owners().count(&file).unwrap(), 2);
}

#[test]
fn files_stay(_: Db) {
    let path = files::new("stay");
    {
        let db = Db::open(&path).unwrap();
        assert_eq!(db.migrate(MIGRATIONS).unwrap(), 1);
        insert!(Owner { name: "ann" }).run(&db).unwrap();
        // Settings are for one call, and end with it.
        sql("PRAGMA foreign_keys = OFF").execute(&db).unwrap();
        assert!(insert!(Sample { label: "x", owner: 99 }).run(&db).is_err());
        let mode: String = sql("PRAGMA journal_mode").one(&db).unwrap();
        assert_eq!(mode, "wal");
    }
    let setup = |c: &rusqlite::Connection| c.execute_batch("PRAGMA cache_size = 77");
    let db = Db::open_with(&path, setup).unwrap();
    assert_eq!(db.migrate(MIGRATIONS).unwrap(), 0);
    assert_eq!(owners().one(&db).unwrap().name, "ann");
    // Both the connection that reads and the one that writes.
    let size = || sql("SELECT cache_size FROM pragma_cache_size").one::<i64>(&db).unwrap();
    assert_eq!(size(), 77);
    assert_eq!(db.write(|tx| sql("PRAGMA cache_size").one::<i64>(tx)).unwrap(), 77);
    let pages =
        db.with_connection(|c| c.query_row("PRAGMA page_count", [], |r| r.get::<_, i64>(0)));
    assert!(pages.unwrap() > 1);
    assert!(Db::open("no/such/folder/a.sqlite").is_err());
}

/// SQL that is prepared already follows a change of its tables, by any connection.
#[test]
fn tables_change_under_prepared_statements(_: Db) {
    #[derive(Debug, PartialEq, FromRow)]
    struct Narrow {
        a: i64,
    }
    #[derive(Debug, PartialEq, FromRow)]
    struct Wide {
        b: String,
        a: i64,
    }
    let db = Db::open(files::new("changing")).unwrap();
    sql("CREATE TABLE t (a INTEGER); INSERT INTO t VALUES (1)").execute(&db).unwrap();
    let all = "SELECT * FROM t";
    assert_eq!(sql(all).to_vec::<Narrow>(&db).unwrap(), [Narrow { a: 1 }]);
    assert!(sql(all).to_vec::<Wide>(&db).is_err());
    sql("ALTER TABLE t ADD COLUMN b TEXT DEFAULT 'x'").execute(&db).unwrap();
    assert_eq!(sql(all).to_vec::<Wide>(&db).unwrap(), [Wide { b: "x".into(), a: 1 }]);
    db.write(|tx| {
        assert_eq!(sql(all).to_vec::<Wide>(tx)?.len(), 1);
        sql("DROP TABLE t").execute(tx)?;
        sql("CREATE TABLE t (b TEXT, c INTEGER, a INTEGER)").execute(tx)?;
        assert!(sql(all).to_vec::<Wide>(tx)?.is_empty());
        sql("INSERT INTO t VALUES ('y', 0, 2)").execute(tx)?;
        assert_eq!(sql(all).to_vec::<Wide>(tx)?, [Wide { b: "y".into(), a: 2 }]);
        Ok(())
    })
    .unwrap();
    assert_eq!(sql(all).to_vec::<Wide>(&db).unwrap(), [Wide { b: "y".into(), a: 2 }]);
}

#[test]
fn raw_sql(_: Db) {
    let db = Db::open(files::new("raw")).unwrap();
    let error = |result: Result<u64>| result.unwrap_err().to_string();
    sql("CREATE TABLE t (a INTEGER); -- done;").execute(&db).unwrap();
    // One that returns rows, or has parameters, is alone.
    let two = sql("INSERT INTO t VALUES (?); DELETE FROM t").bind(1).execute(&db);
    assert!(error(two).contains("Multiple statements"));
    let put = "INSERT INTO t VALUES (1), (2); INSERT INTO t VALUES (3)";
    assert!(error(sql(put).execute(&db)).contains("Multiple statements"));
    assert_eq!(sql("INSERT INTO t VALUES (1), (2)").execute(&db).unwrap(), 2);
    // Reading and writing in all their forms.
    let with = "WITH n AS (SELECT 5 AS a) INSERT INTO t SELECT a FROM n";
    assert_eq!(sql(with).execute(&db).unwrap(), 1);
    let returned = "/* new */ INSERT INTO t VALUES (6) RETURNING a";
    assert_eq!(sql(returned).one::<i64>(&db).unwrap(), 6);
    assert_eq!(sql("WITH n AS (SELECT 5) SELECT * FROM n").one::<i64>(&db).unwrap(), 5);
    assert_eq!(sql("EXPLAIN SELECT 1").execute(&db).unwrap(), 0);
    assert_eq!(sql("SELECT COUNT(*) FROM t").one::<i64>(&db).unwrap(), 4);
    assert_eq!(sql("REPLACE INTO t VALUES (9)").execute(&db).unwrap(), 1);
    sql("DELETE FROM t WHERE a = 9").execute(&db).unwrap();
    assert_eq!(sql("ATTACH ? AS other").bind(":memory:").execute(&db).unwrap(), 0);
    // Handwritten SQL that ends the transaction isn't followed by more.
    let ended = db.write(|tx| {
        sql("COMMIT").execute(tx)?;
        sql("INSERT INTO t VALUES (7)").execute(tx)
    });
    assert!(error(ended).contains("this transaction ended early"));
    // A temporary table is gone with its call.
    db.write(|tx| {
        sql("CREATE TEMP TABLE passing (a)").execute(tx)?;
        sql("INSERT INTO passing VALUES (?)").bind(1).execute(tx)
    })
    .unwrap();
    assert!(error(sql("DELETE FROM passing").execute(&db)).contains("no such table"));
    let broken = sql("SELECT CAST(x'ff' AS TEXT)").one::<String>(&db);
    assert!(broken.is_err(), "{broken:?}");
    // Whoever left a transaction open by hand loses it.
    sql("BEGIN").execute(&db).unwrap();
    assert_eq!(sql("DELETE FROM t WHERE a = 6").execute(&db).unwrap(), 1);
    sql("COMMIT").execute(&db).unwrap_err();
}

/// Others read while one writes, and see a transaction as a whole or not at all.
#[test]
#[queries]
fn threads(_: Db) {
    let db = Db::open(files::new("threads")).unwrap();
    db.migrate(MIGRATIONS).unwrap();
    insert!(Pair { a, b: 1, n: 0 } for a in ["x", "y"]).run(&db).unwrap();
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let writers: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    for _ in 0..50 {
                        db.write(|tx| {
                            for a in ["x", "y"] {
                                let one = pairs().filter(|p| p.a == a);
                                let n = one.clone().select(|p| p.n).one(tx)?;
                                one.update(tx, |p| [p.n.set(n + 1)])?;
                            }
                            Ok(())
                        })
                        .unwrap();
                    }
                })
            })
            .collect();
        for _ in 0..4 {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    let numbers = pairs().select(|p| p.n).to_vec(&db).unwrap();
                    assert_eq!(numbers[0], numbers[1]);
                }
            });
        }
        writers.into_iter().for_each(|w| w.join().unwrap());
        done.store(true, Ordering::Relaxed);
    });
    assert_eq!(pairs().select(|p| p.n).to_vec(&db).unwrap(), [200, 200]);
}

/// Another program that writes to the same file, which another `Db` stands for.
#[test]
fn other_programs(_: Db) {
    let path = files::new("others");
    let ours = Db::open(&path).unwrap();
    ours.migrate(MIGRATIONS).unwrap();
    let theirs = Db::open(&path).unwrap();
    let tx = theirs.begin().unwrap();
    insert!(Owner { name: "theirs" }).run(&tx).unwrap();
    assert_eq!(owners().count(&ours).unwrap(), 0);
    let start = Instant::now();
    std::thread::scope(|scope| {
        let ours = scope.spawn(|| insert!(Owner { name: "ours" }).run(&ours).unwrap());
        std::thread::sleep(Duration::from_millis(200));
        tx.commit().unwrap();
        ours.join().unwrap();
    });
    assert!(start.elapsed() < Duration::from_secs(4));
    assert_eq!(owners().count(&ours).unwrap(), 2);

    let quick = |c: &rusqlite::Connection| c.busy_timeout(Duration::from_millis(50));
    let impatient = Db::open_with(&path, quick).unwrap();
    let tx = theirs.begin().unwrap();
    let late = insert!(Owner { name: "late" }).run(&impatient).unwrap_err();
    assert!(matches!(late.kind(), Some(ErrorKind::Conflict)), "{late:?}");
    drop(tx);
    insert!(Owner { name: "late" }).run(&impatient).unwrap();
}

#[test]
fn migrations(_: Db) {
    let path = files::new("migrations");
    let db = Db::open(&path).unwrap();
    let good = Migration {
        name: "V1__a.sql",
        sql: "\u{feff}CREATE TABLE a (id INTEGER PRIMARY KEY, n INT);
              CREATE TABLE b (id INTEGER PRIMARY KEY, a_id INTEGER REFERENCES a);
              INSERT INTO a VALUES (1, 5); INSERT INTO b VALUES (1, 1);",
    };
    let bad = Migration {
        name: "V2__b.sql",
        sql: "CREATE TABLE c (id INT); -- ação;\nINSERT INTO c VALUES (1);\n\nCREATE TABEL d;",
    };
    let message = |list: &[Migration]| db.migrate(list).unwrap_err().to_string();
    let error = message(&[good, bad]);
    assert!(error.contains("`V2__b.sql`, line 4: near \"TABEL\": syntax error"), "{error}");
    // The first is kept, and the second left nothing behind.
    let tables: Vec<String> = db.schema().unwrap().tables.into_keys().collect();
    assert_eq!(tables, ["a", "b", "queria_migrations"]);

    // SQLite can't change most of a column, so the table is replaced.
    let replace = Migration {
        name: "V2__b.sql",
        sql: "CREATE TABLE new_a (id INTEGER PRIMARY KEY, n TEXT NOT NULL);
              INSERT INTO new_a SELECT id, n FROM a;
              DROP TABLE a;
              ALTER TABLE new_a RENAME TO a;
              CREATE TRIGGER t AFTER INSERT ON a BEGIN DELETE FROM b; SELECT 1; END;",
    };
    let vacuum = Migration { name: "V3__c.sql", sql: "-- no-transaction\nVACUUM;" };
    let all = [good, replace, vacuum];
    // Several programs at the same time.
    let applied: usize = std::thread::scope(|scope| {
        let runs: Vec<_> =
            (0..3).map(|_| scope.spawn(|| Db::open(&path).unwrap().migrate(&all))).collect();
        runs.into_iter().map(|run| run.join().unwrap().unwrap()).sum()
    });
    assert_eq!(applied, 2);
    assert_eq!(sql("SELECT n FROM a JOIN b ON a_id = a.id").one::<String>(&db).unwrap(), "5");
    // Foreign keys are checked again afterwards.
    assert!(sql("INSERT INTO b VALUES (9, 9)").execute(&db).is_err());

    let orphan = Migration { name: "V4__d.sql", sql: "INSERT INTO b VALUES (2, 77);" };
    let error = message(&[good, replace, vacuum, orphan]);
    assert!(
        error.contains("after `V4__d.sql`, `b` has a row that refers to a missing row"),
        "{error}"
    );
    let changed = Migration { sql: "SELECT 2;", ..good };
    assert!(message(&[changed]).contains("`V1__a.sql` was changed after it ran"));
    let halfway = Migration { name: "V4__d.sql", sql: "-- no-transaction\nCREATE TABLE a (x);" };
    message(&[good, replace, vacuum, halfway]);
    assert!(message(&all).contains("`V4__d.sql` stopped halfway earlier"));
}

/// Files with a `COMMIT` or `ROLLBACK` of their own, which never count as done when they aren't.
#[test]
fn migrations_that_end_their_transaction(_: Db) {
    let run = |name: &str, sql: &'static str| {
        let db = Db::open(files::new(name)).unwrap();
        let list = [Migration { name: "V1__a.sql", sql }];
        let result = |r: Result<usize>| r.map_err(|e| e.to_string());
        (result(db.migrate(&list)), result(db.migrate(&list)))
    };
    let halfway = |result: &Result<usize, String>| {
        assert!(result.as_ref().unwrap_err().contains("stopped halfway earlier"), "{result:?}");
    };
    let (first, second) = run("own1", "CREATE TABLE a (x); COMMIT; CREATE TABLE b (x); nonsense");
    assert!(first.unwrap_err().contains("syntax error"));
    halfway(&second);
    assert_eq!(run("own2", "CREATE TABLE a (x); COMMIT;"), (Ok(1), Ok(0)));
    let (first, second) = run("own3", "ROLLBACK; BEGIN; CREATE TABLE b (x);");
    assert!(first.unwrap_err().contains("has a `ROLLBACK`"));
    assert!(second.unwrap_err().contains("has a `ROLLBACK`"));
    let (first, second) = run("own4", "-- no-transaction\nBEGIN; CREATE TABLE a (x);");
    assert!(first.unwrap_err().contains("leaves a transaction open"));
    halfway(&second);
}

/// Programs that start together, on a file that isn't there yet, with a long migration.
#[test]
fn several_programs_start(_: Db) {
    let many = "INSERT INTO a VALUES (1);\n".repeat(3000);
    let slow = format!("-- no-transaction\nCREATE TABLE a (x);\n{many}");
    let list = [
        Migration { name: "V1__a.sql", sql: "CREATE TABLE first (x);" },
        Migration { name: "V2__b.sql", sql: &slow },
        Migration { name: "V3__c.sql", sql: "CREATE TABLE last (x);" },
    ];
    for round in 0..5 {
        let path = files::new(&format!("start{round}"));
        let barrier = std::sync::Barrier::new(4);
        let applied: Vec<usize> = std::thread::scope(|scope| {
            let programs: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        // Too little to wait for the others by itself.
                        let quick = |c: &rusqlite::Connection| c.busy_timeout(Duration::ZERO);
                        Db::open_with(&path, quick).unwrap().migrate(&list).unwrap()
                    })
                })
                .collect();
            programs.into_iter().map(|p| p.join().unwrap()).collect()
        });
        assert_eq!(applied.iter().sum::<usize>(), 3);
        let db = Db::open(&path).unwrap();
        assert_eq!(sql("SELECT COUNT(*) FROM a").one::<i64>(&db).unwrap(), 3000);
        let lock = format!("{}-migration-2", path.display());
        assert!(!std::path::Path::new(&lock).exists());
        // Nothing to do, so whoever writes isn't waited for.
        let tx = db.begin().unwrap();
        assert_eq!(Db::open(&path).unwrap().migrate(&list).unwrap(), 0);
        drop(tx);
    }
}

#[test]
fn unusual_paths(_: Db) {
    for path in [":memory:", "file::memory:", "file:x?mode=memory"] {
        let db = Db::open(path).unwrap();
        sql("CREATE TABLE t (a)").execute(&db).unwrap();
        assert_eq!(sql("SELECT COUNT(*) FROM t").one::<i64>(&db).unwrap(), 0, "{path}");
    }
}

/// What `open_with` does can fail or panic, and the next call works.
#[test]
fn a_setup_that_panics(_: Db) {
    static MODE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    let db = Db::open_with(files::new("setup"), |_| match MODE.load(Ordering::Relaxed) {
        0 => Ok(()),
        1 => panic!("on purpose"),
        _ => Err(rusqlite::Error::InvalidQuery),
    })
    .unwrap();
    let write = || sql("CREATE TABLE IF NOT EXISTS t (a)").execute(&db);
    // This connection isn't used again.
    sql("PRAGMA cache_size = 1").execute(&db).unwrap();
    MODE.store(1, Ordering::Relaxed);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(write)).is_err());
    MODE.store(2, Ordering::Relaxed);
    assert!(write().is_err());
    MODE.store(0, Ordering::Relaxed);
    std::thread::scope(|scope| scope.spawn(write).join().unwrap()).unwrap();
}

#[test]
#[queries]
fn unusual_tables(db: Db) {
    #[table("blanks")]
    #[derive(Clone, Debug, PartialEq)]
    struct Blank {
        #[key]
        #[default]
        id: i64,
        #[default]
        n: i64,
    }
    sql("CREATE TABLE blanks (id INTEGER PRIMARY KEY, n INTEGER NOT NULL DEFAULT 3);
         CREATE TABLE gone (a); CREATE VIEW broken AS SELECT a FROM gone; DROP TABLE gone;
         CREATE TABLE backwards (id INTEGER PRIMARY KEY DESC, at TIMESTAMPTZ);
         CREATE TEMP TABLE blanks (other)")
    .execute(&db)
    .unwrap();
    let schema = db.schema().unwrap();
    schema.check(&[Blank::TABLE]).unwrap();
    assert!(!schema.tables.contains_key("broken"));
    let backwards = &schema.tables["backwards"];
    assert!(!backwards.columns[0].default);
    assert_eq!(backwards.columns[1].kinds[0], queria_sqlite::Kind::Timestamp);
    sql("DROP TABLE temp.blanks").execute(&db).unwrap();

    // Rows with nothing but defaults.
    assert_eq!(insert!(Blank {}).id(&db).unwrap(), 1);
    assert_eq!(insert!(Blank {} for _ in 0..3).run(&db).unwrap(), 3);
    assert_eq!(blanks().sum(&db, |e| e.n).unwrap(), Some(12));
}

const STEPS: &[Migration] = &[
    Migration { name: "V1__a.sql", sql: "CREATE TABLE a (x);" },
    Migration { name: "V2__b.sql", sql: "CREATE TABLE b (x);" },
];

/// A test can use part of the migrations.
#[test]
fn part_of_a_list(_: Db) {
    let count = |db: Db| db.schema().unwrap().tables.len();
    assert_eq!(count(queria_sqlite::__private::test_database(STEPS)), 3);
    assert_eq!(count(queria_sqlite::__private::test_database(&STEPS[..1])), 2);
}

/// Types of columns can be named from where the table is, also in what `row!` makes of them.
mod relative {
    use queria_sqlite::prelude::*;
    use tables::*;

    #[derive(Clone, Debug, PartialEq, SqlType)]
    pub struct Tag(pub String);

    pub mod tables {
        use queria_sqlite::prelude::*;

        #[derive(Clone, Debug, PartialEq, SqlType)]
        pub struct Id(pub i64);

        #[table("shops")]
        #[derive(Clone, Debug)]
        pub struct Shop {
            #[key]
            pub id: self::Id,
            pub tag: Option<super::Tag>,
        }

        #[table("sales")]
        #[derive(Clone, Debug)]
        pub struct Sale {
            #[key]
            pub id: i64,
            #[belongs_to(Shop)]
            pub shop_id: self::Id,
        }
    }

    #[queries]
    #[queria_sqlite::test]
    fn columns(db: Db) {
        sql("CREATE TABLE shops (id INTEGER PRIMARY KEY, tag TEXT);
             CREATE TABLE sales (id INTEGER PRIMARY KEY, shop_id INTEGER NOT NULL)")
        .execute(&db)
        .unwrap();
        let tag = Tag("new".to_owned());
        insert!(Shop { id: Id(7), tag: &tag }).run(&db).unwrap();
        insert!(Sale { id: 1, shop_id: Id(7) }).run(&db).unwrap();
        let sale =
            sales().select(|s| row!(Sold { s.shop_id, tag: s.shop().tag })).one(&db).unwrap();
        assert_eq!((sale.shop_id, sale.tag), (Id(7), Some(tag)));
    }
}
