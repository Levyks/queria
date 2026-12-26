//! What Postgres has and other databases don't. See `common` for how to run them.

mod common;

use common::Server;
use queria_postgres::prelude::*;
use queria_postgres::{Error, ErrorKind, Migration, Value};
use serde_json::json;

const TYPES: &[Migration] = &[Migration {
    name: "V1__types.sql",
    sql: "
        CREATE SCHEMA lab;
        CREATE TYPE lab.\"Color\" AS ENUM ('red', 'dark blue');
        CREATE DOMAIN email AS text CHECK (VALUE LIKE '%@%');
        CREATE TABLE samples (
            id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
            color lab.\"Color\" NOT NULL,
            colors lab.\"Color\"[] NOT NULL DEFAULT '{}',
            tags varchar(20)[] NOT NULL DEFAULT '{}',
            sizes integer[],
            costs numeric(10, 2)[],
            meta jsonb NOT NULL DEFAULT '{}',
            old_meta json,
            cost numeric(20, 5),
            ratio real,
            raw bytea,
            email email,
            seen timestamptz,
            day date,
            clock time,
            address inet,
            lasted interval,
            doubled integer GENERATED ALWAYS AS (cardinality(sizes) * 2) STORED
        );
        CREATE INDEX ON samples USING gin (tags);
        CREATE INDEX ON samples USING gin (meta);",
}];

#[derive(Clone, Copy, Debug, PartialEq, SqlEnum)]
#[sql(type = "lab.Color", rename_all = "lowercase")]
enum Color {
    Red,
    #[sql("dark blue")]
    DarkBlue,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Meta {
    #[serde(default)]
    level: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, SqlType)]
struct Email(String);

#[derive(Clone, Debug, PartialEq, SqlType)]
#[sql(type = "inet")]
struct Address(String);

#[table("samples")]
#[derive(Clone, Debug, PartialEq)]
struct Sample {
    #[key]
    #[default]
    id: uuid::Uuid,
    color: Color,
    #[default]
    colors: Vec<Color>,
    #[default]
    tags: Vec<String>,
    sizes: Option<Vec<i64>>,
    costs: Option<Vec<rust_decimal::Decimal>>,
    #[default]
    meta: Json<Meta>,
    old_meta: Option<serde_json::Value>,
    cost: Option<rust_decimal::Decimal>,
    ratio: Option<f64>,
    raw: Option<Vec<u8>>,
    email: Option<Email>,
    seen: Option<jiff::Timestamp>,
    day: Option<jiff::civil::Date>,
    clock: Option<jiff::civil::Time>,
    address: Option<Address>,
    lasted: Option<String>,
    #[generated]
    doubled: Option<i64>,
}

fn sample(id: u128) -> Sample {
    Sample {
        id: uuid::Uuid::from_u128(id),
        color: Color::DarkBlue,
        colors: vec![Color::Red, Color::DarkBlue],
        tags: vec!["a b".into(), "quote\"d\\,{}".into(), String::new(), "ção".into()],
        sizes: Some(vec![1, -2, 3]),
        costs: Some(vec!["1.50".parse().unwrap(), "-20000.07".parse().unwrap()]),
        meta: Json(Meta { level: 3, note: Some("it's \"ok\"".into()) }),
        old_meta: Some(json!({ "b": [1, null], "a": "x" })),
        cost: Some("-123456789012345.00010".parse().unwrap()),
        ratio: Some(0.5),
        raw: Some(vec![0, 255, 10]),
        email: Some(Email("a@b".into())),
        seen: Some("2026-03-05T10:30:15.250001Z".parse().unwrap()),
        day: Some("1969-12-31".parse().unwrap()),
        clock: Some("23:59:59.5".parse().unwrap()),
        address: Some(Address("10.1.0.0/16".into())),
        lasted: Some("P1Y2M3DT4H5M6.5S".into()),
        doubled: Some(6),
    }
}

#[tokio::test]
#[queries]
async fn types() {
    let server = Server::new("types").await;
    let db = &server.db;
    db.migrate(TYPES).await.unwrap();
    db.check_schema(&[Sample::TABLE]).await.unwrap();
    let full = sample(1);
    samples().insert(db, [&full]).await.unwrap();
    let by_id = |id: u128| samples().filter(move |s| s.id == uuid::Uuid::from_u128(id));
    assert_eq!(by_id(1).one(db).await.unwrap(), full);

    // Nothing but NULLs, empty lists and what the database fills in.
    let id = insert!(Sample { color: Color::Red }).returning(|s| s.id).one(db).await.unwrap();
    let empty = samples().filter(|s| s.id == id).one(db).await.unwrap();
    assert_eq!((empty.color, empty.tags, empty.sizes), (Color::Red, vec![], None));
    assert_eq!((empty.meta, empty.old_meta), (Json(Meta::default()), None));
    assert_eq!((empty.lasted, empty.address, empty.costs, empty.doubled), (None, None, None, None));

    assert_eq!(samples().filter(|s| s.color == Color::DarkBlue).count(db).await.unwrap(), 1);
    assert_eq!(
        samples().filter(|s| s.color.is_in([Color::DarkBlue, Color::Red])).count(db).await.unwrap(),
        2
    );
    assert_eq!(
        samples().filter(|s| s.color.is_distinct_from(Color::Red)).count(db).await.unwrap(),
        1
    );
    assert_eq!(samples().filter(|s| s.tags.has("a b")).count(db).await.unwrap(), 1);
    assert_eq!(samples().filter(|s| s.tags.has_any(["x", "a b"])).count(db).await.unwrap(), 1);
    assert_eq!(samples().filter(|s| s.tags.has_all([""; 0])).count(db).await.unwrap(), 2);
    assert_eq!(samples().filter(|s| s.tags.has("a")).count(db).await.unwrap(), 0);
    assert_eq!(samples().filter(|s| s.colors.has(s.color)).count(db).await.unwrap(), 1);
    assert_eq!(
        samples()
            .filter(|s| s.colors.has_all([Color::Red, Color::DarkBlue]))
            .count(db)
            .await
            .unwrap(),
        1
    );
    assert_eq!(samples().filter(|s| s.sizes.has_any([7, 3])).count(db).await.unwrap(), 1);
    assert_eq!(samples().filter(|s| s.sizes == vec![1, -2, 3]).count(db).await.unwrap(), 1);
    assert_eq!(samples().filter(|s| s.tags.item_count() > 3).count(db).await.unwrap(), 1);
    assert_eq!(
        samples()
            .filter(|s| s.costs.has("1.5".parse::<rust_decimal::Decimal>().unwrap()))
            .count(db)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        samples().filter(|s| s.meta.get_text("note").contains("ok")).count(db).await.unwrap(),
        1
    );
    assert_eq!(samples().filter(|s| s.meta.get("level").is_not_null()).count(db).await.unwrap(), 1);
    assert_eq!(
        samples().filter(|s| s.meta.contains_json(json!({ "level": 3 }))).count(db).await.unwrap(),
        1
    );
    assert_eq!(samples().filter(|s| s.meta.has_key("nothing")).count(db).await.unwrap(), 0);
    assert_eq!(samples().filter(|s| s.email == Email("a@b".into())).count(db).await.unwrap(), 1);
    assert_eq!(
        samples().filter(|s| s.address == Address("10.1.0.0/16".into())).count(db).await.unwrap(),
        1
    );
    let moment: jiff::Timestamp = "2026-03-05T00:00:00Z".parse().unwrap();
    let local =
        by_id(1).select(|s| (s.seen.start_of_day(), s.day.start_of_month(), s.day.add_days(1)));
    let local = local.one(db).await.unwrap();
    let day = |text: &str| Some(text.parse::<jiff::civil::Date>().unwrap());
    assert_eq!(local, (Some(moment), day("1969-12-01"), day("1970-01-01")));
    let parts = by_id(1).select(|s| {
        (
            s.day.hour(),
            s.day.add_months(2),
            s.day.seconds_since("1969-12-30".parse::<jiff::civil::Date>().unwrap()),
        )
    });
    assert_eq!(parts.one(db).await.unwrap(), (Some(0), day("1970-02-28"), Some(86_400)));
    let money = by_id(1).select(|s| (s.cost.round(1), s.cost.floor(), s.cost.to_text())).one(db);
    let money = money.await.unwrap();
    assert_eq!(money.0.unwrap().to_string(), "-123456789012345.0");
    assert_eq!(money.1.unwrap().to_string(), "-123456789012346");
    assert_eq!(money.2.unwrap(), "-123456789012345.00010");

    let level = |level| Json(Meta { level, note: None });
    let changed = by_id(1).update(db, |s| {
        [
            s.color.set(case(s.ratio > 1.0, Color::DarkBlue).otherwise(Color::Red)),
            s.meta.set(level(9)),
            s.tags.set(vec!["z".to_owned()]),
            s.sizes.set(None),
            s.address.set(Address("::1".into())),
            s.lasted.set("90 minutes"),
        ]
    });
    assert_eq!(changed.await.unwrap(), 1);
    let row = by_id(1).one(db).await.unwrap();
    assert_eq!(
        (row.color, row.meta, row.tags, row.sizes),
        (Color::Red, level(9), vec!["z".to_owned()], None)
    );
    assert_eq!((row.address, row.lasted), (Some(Address("::1".into())), Some("PT1H30M".into())));

    // Values that the types here can't hold are errors, not wrong values.
    let read =
        async |text: &str| sql(text).one::<jiff::Timestamp>(db).await.unwrap_err().to_string();
    assert!(read("SELECT 'infinity'::timestamptz AS t").await.contains("column t: infinity"));
    let point = sql("SELECT point(1, 2) AS p").one::<String>(db).await.unwrap_err().to_string();
    assert!(point.contains("column p: point: queria can't read this type"), "{point}");
    let bad = insert!(Sample { color: Color::Red, email: Email("nobody".into()) }).run(db).await;
    assert!(matches!(bad.unwrap_err().kind(), Some(ErrorKind::Check(_))));
    for text in
        ["0", "1.10", "-0.0001", "123456789.987654321", "100000000", "NaN", "0.00", "9999.5"]
    {
        let sent = format!("SELECT ARRAY['{text}'::numeric]");
        let mut row = sql(sent).one::<Vec<Text>>(db).await.unwrap();
        assert_eq!(row.remove(0).0, text);
    }
    server.end().await;
}

/// A number as the database wrote it.
#[derive(Debug)]
struct Text(String);
impl queria_postgres::SqlType for Text {
    type Base = Self;
    type Null = Option<Self>;
    type Map<U: queria_postgres::SqlType<Base = U>> = U;
    type Carry<U: queria_postgres::SqlType> = U;
    const KIND: queria_postgres::Kind = queria_postgres::Kind::Decimal;
    fn to_value(&self) -> Value {
        Value::Decimal(self.0.clone())
    }
    fn from_value(value: Value) -> std::result::Result<Self, queria_postgres::Mismatch> {
        match value {
            Value::Decimal(text) => Ok(Text(text)),
            other => Err(queria_postgres::Mismatch::new("decimal", &other)),
        }
    }
}
impl queria_postgres::Element for Text {}

const JOBS: &[Migration] = &[Migration {
    name: "V1__jobs.sql",
    sql: "
        CREATE TABLE owners (id bigserial PRIMARY KEY, name text NOT NULL UNIQUE);
        CREATE TABLE jobs (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            owner_id bigint REFERENCES owners(id),
            code text NOT NULL,
            region text NOT NULL,
            runs integer NOT NULL DEFAULT 0,
            made timestamptz NOT NULL DEFAULT now(),
            UNIQUE (code, region)
        );",
}];

#[table("owners")]
#[derive(Clone, Debug, PartialEq)]
struct Owner {
    #[key]
    #[generated]
    id: i64,
    name: String,
}

#[table("jobs")]
#[derive(Clone, Debug, PartialEq)]
struct Job {
    #[key]
    #[generated]
    id: i64,
    #[belongs_to(Owner)]
    owner_id: Option<i64>,
    code: String,
    region: String,
    #[default]
    runs: i64,
    #[default]
    made: jiff::Timestamp,
}

#[tokio::test]
#[queries]
async fn returning_and_upserts() {
    let server = Server::new("returning").await;
    let db = &server.db;
    db.migrate(JOBS).await.unwrap();
    db.check_schema(&[Owner::TABLE, Job::TABLE]).await.unwrap();
    let owner = insert!(Owner { name: "ann" }).id(db).await.unwrap();
    let list: Vec<String> = (0..5).map(|i| format!("c{i}")).collect();
    let made = insert!(Job { owner_id: owner, code, region: "eu" } for code in &list)
        .returning(|j| row! { j.id, j.code, owner: j.owner().name });
    let made = made.to_vec(db).await.unwrap();
    assert_eq!(
        made.iter().map(|j| j.code.as_str()).collect::<Vec<_>>(),
        ["c0", "c1", "c2", "c3", "c4"]
    );
    assert!(made.iter().all(|j| j.id > 0 && j.owner.as_deref() == Some("ann")));
    let again = insert!(Job { code, region: "eu" } for code in ["c4", "c5"]).or_ignore();
    assert_eq!(again.returning(|j| j.code).to_vec(db).await.unwrap(), ["c5"]);
    let two = insert!(Job { code, region: "x" } for code in ["a", "b"]).returning(|j| j.id).one(db);
    assert!(two.await.is_err());

    // Whole rows, as a queue does it.
    let claimed = jobs()
        .filter(|j| j.runs == 0)
        .order_by(|j| j.code)
        .take(2)
        .returning(|j| j)
        .update(db, |j| [j.runs.set(j.runs + 1)])
        .await
        .unwrap();
    let mut codes: Vec<_> = claimed.iter().map(|j| (j.code.as_str(), j.runs)).collect();
    codes.sort_unstable();
    assert_eq!(codes, [("c0", 1), ("c1", 1)]);
    let gone = jobs().filter(|j| j.runs == 1).returning(|j| j.id).delete(db).await.unwrap();
    assert_eq!(gone.len(), 2);
    let nothing = jobs().filter(|j| j.runs == 1).returning(|j| j.id).delete(db).await.unwrap();
    assert!(nothing.is_empty());

    let upsert = |code: &'static str, runs: i64| upsert!(Job { code, region: "eu", runs, owner_id: owner } keep owner_id);
    upsert("c9", 1).on(|j| (j.code, j.region)).run(db).await.unwrap();
    upsert("c9", 7).on(|j| (j.code, j.region)).run(db).await.unwrap();
    assert_eq!(jobs().filter(|j| j.code == "c9").select(|j| j.runs).one(db).await.unwrap(), 7);
    // The key is generated, so it can't tell whether a row exists.
    let error = upsert("c9", 8).run(db).await.unwrap_err().to_string();
    assert!(error.contains(".on(|t| t.column)"), "{error}");
    server.end().await;
}

/// Postgres can't lock the optional side of a join, which is what a link becomes.
/// Rows of nothing but defaults, and which column `id` returns.
#[tokio::test]
#[queries]
async fn defaults() {
    #[table("seats")]
    #[derive(Clone, Debug, PartialEq)]
    struct Seat {
        #[key]
        #[default]
        tenant: String,
        #[key]
        #[generated]
        number: i64,
    }
    let server = Server::new("defaults").await;
    let db = &server.db;
    let create = "CREATE TABLE seats (tenant text DEFAULT 'eu',
                  number bigint GENERATED ALWAYS AS IDENTITY, PRIMARY KEY (tenant, number))";
    sql(create).execute(db).await.unwrap();
    assert_eq!(insert!(Seat {}).id(db).await.unwrap(), 1);
    assert_eq!(insert!(Seat {} for _ in 0..3).run(db).await.unwrap(), 3);
    let made = insert!(Seat {}).returning(|s| (s.tenant, s.number)).one(db).await.unwrap();
    assert_eq!(made, ("eu".to_owned(), 5));
    server.end().await;
}

#[tokio::test]
#[queries]
async fn locks_with_links() {
    let server = Server::new("locks").await;
    let db = &server.db;
    db.migrate(JOBS).await.unwrap();
    let ann = insert!(Owner { name: "ann" }).id(db).await.unwrap();
    insert!(Job { code: "a", region: "eu", owner_id: ann }).run(db).await.unwrap();
    insert!(Job { code: "b", region: "eu" }).run(db).await.unwrap();
    db.write(async |tx| {
        let of_ann = jobs().filter(|j| j.owner().name == "ann").for_update().to_vec(&tx).await?;
        assert_eq!(of_ann.len(), 1);
        let joined =
            jobs().join(owners(), |j, o| j.owner_id == o.id).select(|(j, o)| (j.id, o.name));
        assert_eq!(joined.for_update().to_vec(&tx).await?.len(), 1);
        let left =
            jobs().left_join(owners(), |j, o| j.owner_id == o.id).select(|(j, o)| (j.id, o.name));
        assert_eq!(left.for_update().to_vec(&tx).await?.len(), 2);
        // The owner of the first query isn't locked, but the one of the second is.
        let free = sql("SELECT count(*) FROM owners FOR UPDATE NOWAIT");
        let free: Result<i64> = free.one(db).await;
        assert!(free.is_err());
        Ok(())
    })
    .await
    .unwrap();
    server.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn migrations() {
    let server = Server::new("migrations").await;
    let db = &server.db;
    let good = Migration { name: "V1__a.sql", sql: "CREATE TABLE a (id int); -- ;\nSELECT 1;" };
    let bad = Migration {
        name: "V2__b.sql",
        sql: "CREATE TABLE b (id int);\n-- ação\nCREATE TABLE c (id nothing);",
    };
    let error = db.migrate(&[good, bad]).await.unwrap_err().to_string();
    assert!(error.contains("`V2__b.sql`, line 3: type \"nothing\" does not exist"), "{error}");
    // The first is kept, and the second left nothing behind.
    let tables: Vec<String> = db.schema().await.unwrap().tables.into_keys().collect();
    assert_eq!(tables, ["a", "queria_migrations"]);

    let function = Migration {
        name: "V2__b.sql",
        sql: "SELECT set_config('search_path', '', false);
              CREATE FUNCTION public.f() RETURNS int LANGUAGE plpgsql AS $body$
              BEGIN PERFORM 1; RETURN 2; END; $body$;",
    };
    let index = Migration {
        name: "V3__index.sql",
        sql: "-- no-transaction\nCREATE INDEX CONCURRENTLY a_id ON a (id);",
    };
    let all = [good, function, index];
    // Several programs at the same time.
    let runs: Vec<_> = (0..3)
        .map(|_| {
            let db = Db::connect(&server.url).unwrap();
            tokio::spawn(async move { db.migrate(&all).await.unwrap() })
        })
        .collect();
    let mut applied = 0;
    for run in runs {
        applied += run.await.unwrap();
    }
    assert_eq!(applied, 2);
    let changed = Migration { sql: "SELECT 2;", ..good };
    let error = db.migrate(&[changed]).await.unwrap_err().to_string();
    assert!(error.contains("`V1__a.sql` was changed after it ran"), "{error}");
    let late = Migration { name: "V4__late.sql", sql: "-- no-transaction\nCREATE TABLE a ();" };
    let error = db.migrate(&[good, function, index, late]).await.unwrap_err();
    assert!(matches!(error, Error::Migration(_)));
    let error = db.migrate(&all).await.unwrap_err().to_string();
    assert!(error.contains("`V4__late.sql` stopped halfway earlier"), "{error}");
    server.end().await;
}

#[tokio::test]
async fn migrations_in_unusual_places() {
    let server = Server::new("places").await;
    let one = Migration { name: "V1__a.sql", sql: "\u{feff}CREATE TABLE a (id int);" };
    assert_eq!(server.db.migrate(&[one]).await.unwrap(), 1);
    // Another schema has a history of its own, though it finds the first one too.
    sql("CREATE SCHEMA other").execute(&server.db).await.unwrap();
    let url = format!("{}?options=-c%20search_path=other,public", server.url);
    let other = Db::connect(&url).unwrap();
    let late = Migration {
        name: "V2__late.sql",
        sql:
            "CREATE TABLE b (id int PRIMARY KEY, up int REFERENCES b DEFERRABLE INITIALLY DEFERRED);
              INSERT INTO b VALUES (1, 2);",
    };
    let error = other.migrate(&[one, late]).await.unwrap_err().to_string();
    assert!(error.contains("`V2__late.sql`, at its end: insert or update"), "{error}");
    let tables: Vec<_> = other.schema().await.unwrap().tables.into_keys().collect();
    assert_eq!(tables, ["a", "public.a", "public.queria_migrations", "queria_migrations"]);
    other.close().await.unwrap();
    server.end().await;
}

#[tokio::test]
async fn check_reports_every_difference() {
    #[table("samples", cols = Wrong)]
    #[allow(dead_code)]
    struct WrongRow {
        id: String,
        color: String,
        sizes: Vec<String>,
        meta: Option<serde_json::Value>,
        doubled: Option<i64>,
        nothing: i64,
    }
    let server = Server::new("check").await;
    server.db.migrate(TYPES).await.unwrap();
    let Err(Error::Schema(problems)) = server.db.check_schema(&[WrongRow::TABLE]).await else {
        panic!("it should fail");
    };
    let expected = [
        "`samples.id` is uuid, which isn't Text",
        "`samples.id` is in the primary key, so it needs `#[key]`",
        "`samples.color` is lab.\"Color\", which isn't Text",
        "`samples.sizes` is integer[], which isn't an array of Text",
        "`samples.sizes` can be NULL, so it must be an `Option`",
        "`samples.meta` can't be NULL, so it isn't an `Option`",
        "`samples.doubled` is generated, so it needs `#[generated]`",
        "`samples.nothing` doesn't exist",
    ];
    assert_eq!(problems, expected);
    server.end().await;
}

#[test]
fn addresses_without_a_server_fail_when_used() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let db = Db::connect("postgres://nobody@127.0.0.1:1/nothing?connect_timeout=2").unwrap();
        let error = sql("SELECT 1").one::<i64>(&db).await.unwrap_err();
        assert!(error.to_string().starts_with("error connecting to server: "), "{error}");
    });
}
