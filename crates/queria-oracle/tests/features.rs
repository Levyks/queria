//! What is special about Oracle. See `common` for how to run them.

mod common;

use common::Server;
use queria_oracle::prelude::*;
use queria_oracle::{Error, ErrorKind, Migration};
use serde_json::json;

const TYPES: &[Migration] = &[Migration {
    name: "V1__types.sql",
    sql: "
        CREATE TABLE samples (
            id RAW(16) DEFAULT SYS_GUID() PRIMARY KEY,
            code CHAR(3) DEFAULT 'x' NOT NULL,
            whole NUMBER(18),
            \"Mixed\" INTEGER,
            \"lower\" NUMBER(20),
            flag NUMBER(1),
            cost NUMBER(38, 10),
            free NUMBER,
            ratio BINARY_DOUBLE,
            half FLOAT,
            small BINARY_FLOAT,
            title NVARCHAR2(50),
            body CLOB,
            national NCLOB,
            raw_data RAW(2000),
            image BLOB,
            day DATE,
            local TIMESTAMP,
            exact TIMESTAMP(9),
            seen TIMESTAMP WITH TIME ZONE,
            here TIMESTAMP WITH LOCAL TIME ZONE,
            clock INTERVAL DAY(0) TO SECOND(6),
            lasted INTERVAL YEAR TO MONTH,
            meta VARCHAR2(4000) CHECK (meta IS JSON),
            large_meta CLOB CHECK (large_meta IS JSON),
            doubled NUMBER(20) GENERATED ALWAYS AS (whole * 2) VIRTUAL
        );",
}];

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Meta {
    level: i64,
    note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, SqlType)]
struct Title(String);

#[table("samples")]
#[derive(Clone, Debug, PartialEq)]
struct Sample {
    #[key]
    #[default]
    id: uuid::Uuid,
    #[default]
    code: String,
    whole: Option<i64>,
    #[column("Mixed")]
    mixed: Option<i64>,
    #[column("\"lower\"")]
    lower: Option<u64>,
    flag: Option<bool>,
    cost: Option<rust_decimal::Decimal>,
    free: Option<rust_decimal::Decimal>,
    ratio: Option<f64>,
    half: Option<f64>,
    small: Option<f64>,
    title: Option<Title>,
    body: Option<String>,
    national: Option<String>,
    raw_data: Option<Vec<u8>>,
    image: Option<Vec<u8>>,
    day: Option<jiff::civil::Date>,
    local: Option<jiff::civil::DateTime>,
    exact: Option<jiff::civil::DateTime>,
    seen: Option<jiff::Timestamp>,
    here: Option<jiff::Timestamp>,
    clock: Option<jiff::civil::Time>,
    lasted: Option<String>,
    meta: Option<Json<Meta>>,
    large_meta: Option<serde_json::Value>,
    #[generated]
    doubled: Option<i64>,
}

fn sample(id: u128) -> Sample {
    Sample {
        id: uuid::Uuid::from_u128(id),
        code: "abc".into(),
        whole: Some(-999_999_999_999_999_999),
        mixed: Some(i64::MIN),
        lower: Some(u64::MAX),
        flag: Some(true),
        cost: Some("-1234567890123456.0001".parse().unwrap()),
        free: Some("0.0000000000000000000001".parse().unwrap()),
        ratio: Some(0.1 + 0.2),
        half: Some(1e-20),
        small: Some(-1.5),
        title: Some(Title("ação €😀".into())),
        body: Some("aé€😀\n".repeat(20_000)),
        national: Some("né😀".into()),
        raw_data: Some((0..=255).collect()),
        image: Some(vec![7; 100_000]),
        day: Some("1969-12-31".parse().unwrap()),
        local: Some("0001-01-01T00:00:00".parse().unwrap()),
        exact: Some("9999-12-31T23:59:59.999999".parse().unwrap()),
        seen: Some("1969-12-31T23:59:59.250001Z".parse().unwrap()),
        here: Some("2026-03-05T10:30:15Z".parse().unwrap()),
        clock: Some("23:59:59.5".parse().unwrap()),
        lasted: Some("+01-02".into()),
        meta: Some(Json(Meta { level: 3, note: Some("it's \"ok\"".into()) })),
        large_meta: Some(json!({ "b": [1, null, "é".repeat(10_000)], "a": 1.5 })),
        doubled: Some(-1_999_999_999_999_999_998),
    }
}

#[tokio::test]
#[queries]
async fn types() {
    let server = Server::new().await;
    let db = &server.db;
    db.migrate(TYPES).await.unwrap();
    db.check_schema(&[Sample::TABLE]).await.unwrap();
    let full = sample(1);
    samples().insert(db, [&full]).await.unwrap();
    let by_id = |id: u128| samples().filter(move |s| s.id == uuid::Uuid::from_u128(id));
    assert_eq!(by_id(1).one(db).await.unwrap(), full);

    // Nothing but NULLs and what the database fills in, alone and among others in a list.
    let id = insert!(Sample { whole: None }).id(db).await.unwrap();
    let empty = samples().filter(|s| s.id == id).one(db).await.unwrap();
    assert_eq!((empty.code.as_str(), empty.whole, empty.body), ("x  ", None, None));
    assert_eq!((empty.meta, empty.clock, empty.seen, empty.doubled), (None, None, None, None));
    let mut nulls = Sample { id: uuid::Uuid::from_u128(3), ..empty_sample() };
    samples().insert(db, [&nulls, &sample(4), &sample(5)]).await.unwrap();
    assert_eq!(by_id(3).one(db).await.unwrap(), nulls);
    assert_eq!(by_id(5).one(db).await.unwrap(), sample(5));
    nulls.local = Some("2026-03-05T10:30:15".parse().unwrap());
    nulls.ratio = Some(f64::INFINITY);
    let fraction = sample(6);
    let mut plain = nulls.clone();
    plain.id = uuid::Uuid::from_u128(7);
    samples().insert(db, [&plain, &fraction]).await.unwrap();
    assert_eq!(by_id(7).one(db).await.unwrap(), plain);
    assert_eq!(by_id(6).one(db).await.unwrap(), fraction);
    samples().filter(|s| s.id != uuid::Uuid::from_u128(1)).delete(db).await.unwrap();

    // Each value finds its row, also in lists of every length.
    macro_rules! finds {
        ($($column:ident)*) => { $({
            let value = full.$column.clone().unwrap();
            let found = samples().filter(|s| s.$column.eq(value.clone())).count(db).await.unwrap();
            assert_eq!(found, 1, stringify!($column));
            let found = samples().filter(|s| s.$column.is_in([value.clone()])).count(db).await;
            assert_eq!(found.unwrap(), 1, stringify!($column));
            let found = samples().filter(|s| s.$column.is_distinct_from(value.clone())).count(db);
            assert_eq!(found.await.unwrap(), 0, stringify!($column));
            let many = vec![value.clone(); 1500];
            let found = samples().filter(|s| s.$column.is_in(&many)).count(db).await;
            assert_eq!(found.unwrap(), 1, stringify!($column));
        })* };
    }
    finds!(whole mixed lower flag cost free ratio half small title raw_data day local exact seen here);
    let clock = full.clock.unwrap();
    assert_eq!(samples().filter(|s| s.clock == clock).count(db).await.unwrap(), 1);
    let ids = vec![full.id; 1001];
    assert_eq!(samples().filter(|s| s.id.is_in(&ids)).count(db).await.unwrap(), 1);
    assert_eq!(samples().filter(|s| s.body.contains("😀\na")).count(db).await.unwrap(), 1);

    // An upsert with long values, and one that changes them to NULL.
    let mut other = sample(1);
    other.body = Some("é".repeat(40_000));
    other.image = Some(vec![1; 40_000]);
    let upsert = |s: &Sample| {
        upsert!(Sample {
            id: s.id,
            body: &s.body,
            image: &s.image,
            seen: s.seen,
            clock: s.clock,
            flag: s.flag,
            ratio: s.ratio
        })
    };
    upsert(&other).run(db).await.unwrap();
    assert_eq!(by_id(1).one(db).await.unwrap(), other);
    (other.body, other.image, other.seen, other.clock) = (None, None, None, None);
    (other.flag, other.ratio) = (None, None);
    upsert(&other).run(db).await.unwrap();
    assert_eq!(by_id(1).one(db).await.unwrap(), other);
    let list = [sample(1), sample(8), nulls];
    let both = upsert!(Sample { id: s.id, body: &s.body, image: &s.image } for s in &list);
    both.run(db).await.unwrap();
    assert_eq!(by_id(8).select(|s| s.image).one(db).await.unwrap(), list[1].image);
    assert_eq!(samples().count(db).await.unwrap(), 3);

    // What comes back from a statement that writes.
    let back = by_id(8).returning(|s| {
        (
            (s.id, s.code, s.whole, s.flag, s.cost, s.ratio),
            (s.title, s.day, s.local, s.here, s.clock),
            (s.whole + 1, s.day.add_days(1), s.code.concat("!"), s.whole.is_null()),
        )
    });
    let update = |s: Samples| {
        [
            s.title.set(Title("é".into())),
            s.day.set(full.day),
            s.local.set(full.exact),
            s.here.set(full.seen),
            s.clock.set(full.clock),
            s.ratio.set(0.5),
            s.flag.set(false),
        ]
    };
    let mut back = back.update(db, update).await.unwrap();
    let (first, second, third) = back.remove(0);
    let id = uuid::Uuid::from_u128(8);
    assert_eq!(first, (id, "x  ".to_owned(), None, Some(false), None, Some(0.5)));
    assert_eq!(second, (Some(Title("é".into())), full.day, full.exact, full.seen, full.clock));
    let next_day = Some("1970-01-01".parse().unwrap());
    assert_eq!(third, (None, next_day, "x  !".to_owned(), true));

    // Values that the types here can't hold are errors, not wrong values.
    let error = sql("SELECT 1.5 AS a FROM dual").one::<i64>(db).await.unwrap_err().to_string();
    assert!(error.contains("column A: expected i64"), "{error}");
    let long = sql("SELECT INTERVAL '30' HOUR AS a FROM dual").one::<jiff::civil::Time>(db).await;
    assert!(long.unwrap_err().to_string().contains("column A"));
    let time = "SELECT TO_DATE('2026-03-05 10', 'YYYY-MM-DD HH24') AS a FROM dual";
    let error = sql(time).one::<jiff::civil::Date>(db).await.unwrap_err().to_string();
    assert!(error.contains("column A: expected date, found Text(\"2026-03-05 10:00:00"), "{error}");
    let before = sql("SELECT DATE '-0001-02-03' FROM dual").one::<jiff::civil::Date>(db).await;
    assert_eq!(before.unwrap(), jiff::civil::date(0, 2, 3));
    let late = by_id(1).update(db, |s| {
        [s.local.set("-009999-01-01T00:00:00".parse::<jiff::civil::DateTime>().unwrap())]
    });
    assert!(late.await.unwrap_err().to_string().contains("between the years"));
    let object = sql("SELECT XMLTYPE('<a/>') AS x FROM dual").one::<String>(db).await;
    assert!(
        object.unwrap_err().to_string().contains("column X: the type SYS.XMLTYPE can't be read")
    );
    assert_eq!(samples().count(db).await.unwrap(), 3);
    server.end().await;
}

fn empty_sample() -> Sample {
    Sample {
        id: uuid::Uuid::nil(),
        code: "   ".into(),
        whole: None,
        mixed: None,
        lower: None,
        flag: None,
        cost: None,
        free: None,
        ratio: None,
        half: None,
        small: None,
        title: None,
        body: None,
        national: None,
        raw_data: None,
        image: None,
        day: None,
        local: None,
        exact: None,
        seen: None,
        here: None,
        clock: None,
        lasted: None,
        meta: None,
        large_meta: None,
        doubled: None,
    }
}

/// Things that Oracle can't do, or does in its own way.
#[tokio::test]
#[queries]
async fn what_is_different() {
    let server = Server::new().await;
    let db = &server.single();
    db.migrate(TYPES).await.unwrap();
    let full = sample(1);
    let short = Sample { code: "a".into(), body: None, ..sample(2) };
    samples().insert(db, [&full, &short]).await.unwrap();
    let body = full.body.clone().unwrap();
    assert!(samples().filter(|s| s.body == &body).count(db).await.is_err());
    assert!(samples().order_by(|s| s.body).to_vec(db).await.is_err());
    assert!(samples().select(|s| s.body).distinct().to_vec(db).await.is_err());
    assert_eq!(samples().filter(|s| s.body.is_null()).count(db).await.unwrap(), 1);
    assert_eq!(samples().filter(|s| s.code == "a").count(db).await.unwrap(), 0);
    assert_eq!(samples().filter(|s| s.code == "a  ").count(db).await.unwrap(), 1);
    let nanoseconds = "UPDATE samples SET exact = TIMESTAMP '1969-12-31 23:59:59.123456789'";
    sql(nanoseconds).execute(db).await.unwrap();
    let exact = samples().select(|s| s.exact).first(db).await.unwrap().unwrap();
    assert_eq!(exact, Some("1969-12-31T23:59:59.123456".parse().unwrap()));

    // The next user of a connection finds these.
    let table = "CREATE GLOBAL TEMPORARY TABLE scratch (id NUMBER) ON COMMIT PRESERVE ROWS";
    sql(table).execute(db).await.unwrap();
    sql("BEGIN INSERT INTO scratch VALUES (1); END;").execute(db).await.unwrap();
    assert_eq!(sql("SELECT COUNT(*) FROM scratch").one::<i64>(db).await.unwrap(), 1);
    // Dropping it needs an empty one.
    sql("TRUNCATE TABLE scratch").execute(db).await.unwrap();
    db.clone().close().await.unwrap();
    server.end().await;
}

/// What comes back from a statement that writes is as long as it is.
#[tokio::test]
#[queries]
async fn returning_long_values() {
    #[table("docs")]
    #[derive(Clone, Debug, PartialEq)]
    struct Doc {
        #[key]
        id: i64,
        tag: Option<String>,
        body: Option<String>,
        image: Option<Vec<u8>>,
        small: Option<Vec<u8>>,
        meta: Option<serde_json::Value>,
    }
    let server = Server::new().await;
    // One connection, whose temporary LOBs would add up.
    let db = &server.single();
    let meta = server.json("meta").await;
    sql(format!(
        "CREATE TABLE docs (id NUMBER(9) PRIMARY KEY, tag VARCHAR2(20), body CLOB, image BLOB,
         small RAW(100), {meta})"
    ))
    .execute(db)
    .await
    .unwrap();
    for (id, length) in (0..).zip([1, 2000, 2001, 4000, 4001, 20_000, 32_767, 32_768, 100_000]) {
        let doc = |id: i64| Doc {
            id,
            tag: Some("é😀".into()),
            body: Some("é😀x".repeat(length / 3 + 1)),
            image: Some(vec![7; length]),
            small: (id % 2 == 0).then(|| vec![1, 2]),
            meta: Some(json!({ "a": "é".repeat(length / 2) })),
        };
        let empty =
            Doc { id: 50 + id, tag: None, body: None, image: None, small: None, meta: None };
        let rows = [doc(id), empty, doc(100 + id)];
        let made = insert!(
            Doc { id: r.id, tag: &r.tag, body: &r.body, image: &r.image, small: &r.small,
                  meta: &r.meta } for r in &rows
        );
        let made = made.returning(|d| d).to_vec(db).await.unwrap();
        assert!(made == rows, "{length}");
        let ids = [id, 50 + id];
        let some = docs().filter(|d| d.id.is_in(ids)).order_by(|d| d.id);
        let mut gone = some.returning(|d| d).delete(db).await.unwrap();
        gone.sort_by_key(|d| d.id);
        assert!(gone == rows[..2], "{length}");
    }
    // In a list only the last one is too long, and those before it aren't written twice.
    let list = |from: i64| {
        (from..from + 3).map(move |id| Doc {
            id,
            tag: Some("t".into()),
            body: Some("x".repeat(if id == from + 2 { 50_000 } else { 3 })),
            image: None,
            small: None,
            meta: None,
        })
    };
    let before = docs().count(db).await.unwrap();
    db.write(async |tx| {
        docs().filter(|d| d.id == 0).update(&tx, |d| [d.tag.set("kept")]).await?;
        let rows: Vec<_> = list(1000).collect();
        let made = insert!(Doc { id: r.id, tag: &r.tag, body: &r.body } for r in &rows);
        assert!(made.returning(|d| d).to_vec(&tx).await? == rows);
        Ok(())
    })
    .await
    .unwrap();
    let rows: Vec<_> = list(2000).collect();
    let made = insert!(Doc { id: r.id, tag: &r.tag, body: &r.body } for r in &rows);
    assert!(made.returning(|d| d).to_vec(db).await.unwrap() == rows);
    assert_eq!(docs().count(db).await.unwrap(), before + 6);

    let session = "SELECT cache_lobs + nocache_lobs + abstract_lobs FROM v$temporary_lobs
                   WHERE sid = :1";
    let sid: i64 =
        sql("SELECT TO_NUMBER(SYS_CONTEXT('USERENV', 'SID')) FROM dual").one(db).await.unwrap();
    let admin = server.admin();
    let left = sql(session).bind(sid).first::<i64>(&admin).await.unwrap();
    assert_eq!(left.unwrap_or_default(), 0);
    admin.close().await.unwrap();
    db.clone().close().await.unwrap();
    server.end().await;
}

/// `JSON` exists since Oracle 21, and `BOOLEAN` since Oracle 23.
#[tokio::test]
#[queries]
async fn newer_types() {
    #[table("docs")]
    #[derive(Clone, Debug, PartialEq)]
    struct Doc {
        #[key]
        id: i64,
        meta: Json<Meta>,
        free: Option<serde_json::Value>,
    }
    #[table("switches", cols = Switches)]
    #[derive(Clone, Debug, PartialEq)]
    struct Switch {
        #[key]
        id: i64,
        on: Option<bool>,
    }
    let server = Server::new().await;
    let db = &server.db;
    let (meta, free) = (server.json("meta").await, server.json("free").await);
    sql(format!("CREATE TABLE docs (id NUMBER(9) PRIMARY KEY, {meta} NOT NULL, {free})"))
        .execute(db)
        .await
        .unwrap();
    db.check_schema(&[Doc::TABLE]).await.unwrap();
    let long = json!({ "x": "é".repeat(50_000), "y": [1.5, -2, true, null], "z": {} });
    let rows = [
        Doc { id: 1, meta: Json(Meta::default()), free: Some(long) },
        Doc { id: 2, meta: Json(Meta { level: 9, note: Some("\"".into()) }), free: None },
    ];
    docs().insert(db, &rows).await.unwrap();
    for _ in 0..2 {
        assert_eq!(docs().order_by(|d| d.id).to_vec(db).await.unwrap(), rows);
    }

    let made = sql("CREATE TABLE switches (id NUMBER(9) PRIMARY KEY, \"ON\" BOOLEAN)").execute(db);
    match made.await {
        Ok(_) => {}
        Err(e) if e.to_string().starts_with("ORA-00902") => return server.end().await,
        Err(e) => panic!("{e}"),
    }
    db.check_schema(&[Switch::TABLE]).await.unwrap();
    let rows = [(1, Some(true)), (2, Some(false)), (3, None)].map(|(id, on)| Switch { id, on });
    switches().insert(db, &rows).await.unwrap();
    assert_eq!(switches().order_by(|s| s.id).to_vec(db).await.unwrap(), rows);
    let on = switches().filter(|s| s.on == true).select(|s| s.id).to_vec(db).await.unwrap();
    assert_eq!(on, [1]);
    let off = switches().filter(|s| !s.on.coalesce(false)).count(db).await.unwrap();
    assert_eq!(off, 2);
    server.end().await;
}

const JOBS: &[Migration] = &[Migration {
    name: "V1__jobs.sql",
    sql: "
        CREATE TABLE owners (
            id NUMBER GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name VARCHAR2(50) NOT NULL UNIQUE
        );
        CREATE TABLE jobs (
            id NUMBER(18) GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            owner_id NUMBER REFERENCES owners(id),
            code VARCHAR2(50) NOT NULL,
            region VARCHAR2(50) NOT NULL,
            runs NUMBER(9) DEFAULT 0 NOT NULL,
            made TIMESTAMP WITH TIME ZONE DEFAULT SYSTIMESTAMP NOT NULL,
            CONSTRAINT jobs_code UNIQUE (code, region)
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
    let server = Server::new().await;
    let db = &server.db;
    db.migrate(JOBS).await.unwrap();
    db.check_schema(&[Owner::TABLE, Job::TABLE]).await.unwrap();
    let owner = insert!(Owner { name: "ann" }).id(db).await.unwrap();
    let list: Vec<String> = (0..5).map(|i| format!("c{i}")).collect();
    let made = insert!(Job { owner_id: owner, code, region: "eu" } for code in &list)
        .returning(|j| row! { j.id, j.code, j.made });
    let made = made.to_vec(db).await.unwrap();
    assert_eq!(
        made.iter().map(|j| j.code.as_str()).collect::<Vec<_>>(),
        ["c0", "c1", "c2", "c3", "c4"]
    );
    let now = jiff::Timestamp::now();
    assert!(made.iter().all(|j| j.id > 0 && (now - j.made).as_secs().abs() < 600));
    // It looks at the key, which the database makes here.
    let again = insert!(Job { code, region: "eu" } for code in ["c4", "c5"]).or_ignore();
    assert!(again.run(db).await.unwrap_err().violates("jobs_code"));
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
        no: i64,
    }
    let server = Server::new().await;
    let db = &server.db;
    let create = "CREATE TABLE seats (tenant VARCHAR2(9) DEFAULT 'eu',
                  no NUMBER GENERATED ALWAYS AS IDENTITY, PRIMARY KEY (tenant, no))";
    sql(create).execute(db).await.unwrap();
    assert_eq!(insert!(Seat {}).id(db).await.unwrap(), 1);
    assert_eq!(insert!(Seat {} for _ in 0..3).run(db).await.unwrap(), 3);
    let made = insert!(Seat {}).returning(|s| (s.tenant, s.no)).one(db).await.unwrap();
    assert_eq!(made, ("eu".to_owned(), 5));
    server.end().await;
}

#[tokio::test]
#[queries]
async fn locks_with_links() {
    let server = Server::new().await;
    let db = &server.db;
    db.migrate(JOBS).await.unwrap();
    let ann = insert!(Owner { name: "ann" }).id(db).await.unwrap();
    insert!(Job { code: "a", region: "eu", owner_id: ann }).run(db).await.unwrap();
    insert!(Job { code: "b", region: "eu" }).run(db).await.unwrap();
    db.write(async |tx| {
        let of_ann = jobs().filter(|j| j.owner().name == "ann").for_update().to_vec(&tx).await?;
        assert_eq!(of_ann.len(), 1);
        // Everything in the query is locked, links too.
        let free = sql("SELECT name FROM owners FOR UPDATE NOWAIT").to_vec::<String>(db).await;
        assert!(free.unwrap_err().to_string().starts_with("ORA-00054"));
        let left =
            jobs().left_join(owners(), |j, o| j.owner_id == o.id).select(|(j, o)| (j.id, o.name));
        assert_eq!(left.for_update().to_vec(&tx).await?.len(), 2);
        Ok(())
    })
    .await
    .unwrap();
    server.end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn migrations() {
    let server = Server::new().await;
    let db = &server.db;
    let good = Migration { name: "V1__a.sql", sql: "CREATE TABLE a (id NUMBER); -- ;\n" };
    let bad = Migration {
        name: "V2__b.sql",
        sql: "-- ação\nCREATE TABLE b (\n  id nothing\n);\nCREATE TABLE c (id NUMBER);",
    };
    let error = db.migrate(&[good, bad]).await.unwrap_err().to_string();
    assert!(error.contains("`V2__b.sql`, line 3: ORA-00902"), "{error}");
    // The first is kept. The other one did nothing before it failed, so it can run again.
    let tables: Vec<String> = db.schema().await.unwrap().tables.into_keys().collect();
    assert_eq!(tables, ["a", "queria_migrations"]);

    let blocks = Migration {
        name: "V2__b.sql",
        sql: "ALTER SESSION SET CURRENT_SCHEMA = SYSTEM;
              ALTER SESSION SET NLS_DATE_FORMAT = 'DD';
              CREATE OR REPLACE FUNCTION {name}.f RETURN NUMBER AS
              BEGIN
                  RETURN 2; -- not the end; yet
              END;
              /
              CREATE TRIGGER {name}.t BEFORE INSERT ON {name}.a FOR EACH ROW
              BEGIN
                  :new.id := NVL(:new.id, {name}.f());
              END;
              /
              INSERT INTO {name}.a VALUES (NULL);",
    };
    let own = blocks.sql.replace("{name}", server.name());
    let blocks = Migration { sql: &own, ..blocks };
    let rows = Migration {
        name: "V3__rows.sql",
        sql: "INSERT INTO a SELECT LEVEL FROM dual CONNECT BY LEVEL <= 3;\nDELETE FROM a WHERE id = 1;",
    };
    let all = [good, blocks, rows];
    // Several programs at the same time.
    let runs = (0..4).map(|_| {
        let db = Db::connect(&server.url).unwrap();
        let all = all.map(|m| (m.name.to_owned(), m.sql.to_owned()));
        tokio::spawn(async move {
            let all: Vec<_> = all.iter().map(|(name, sql)| Migration { name, sql }).collect();
            db.migrate(&all).await.unwrap()
        })
    });
    let mut applied = 0;
    for run in runs.collect::<Vec<_>>() {
        applied += run.await.unwrap();
    }
    assert_eq!(applied, 2);
    let ids: Vec<i64> = sql("SELECT id FROM a ORDER BY id").to_vec(db).await.unwrap();
    assert_eq!(ids, [2, 2, 3]);
    assert_eq!(db.migrate(&all).await.unwrap(), 0);

    let changed = Migration { sql: "SELECT 2 FROM dual;", ..good };
    let error = db.migrate(&[changed]).await.unwrap_err().to_string();
    assert!(error.contains("`V1__a.sql` was changed after it ran"), "{error}");

    // One that only changes rows is saved as a whole or not at all.
    let half = Migration {
        name: "V4__half.sql",
        sql: "DELETE FROM a;\nINSERT INTO a VALUES (1);\nINSERT INTO a VALUES ('x');",
    };
    let error = db.migrate(&[good, blocks, rows, half]).await.unwrap_err().to_string();
    assert!(error.contains("`V4__half.sql`, line 3: ORA-01722"), "{error}");
    assert_eq!(sql("SELECT COUNT(*) FROM a").one::<i64>(db).await.unwrap(), 3);

    // A procedure that was made, but doesn't compile.
    let broken = Migration {
        name: "V4__broken.sql",
        sql: "\nCREATE PROCEDURE p AS\nBEGIN\n    nothing;\nEND;\n/\n",
    };
    let error = db.migrate(&[good, blocks, rows, broken]).await.unwrap_err().to_string();
    assert!(error.contains("`V4__broken.sql`, line 4: PLS-00201: identifier 'NOTHING'"), "{error}");
    let error = db.migrate(&all).await.unwrap_err().to_string();
    assert!(error.contains("`V4__broken.sql` stopped halfway earlier"), "{error}");
    server.end().await;
}

#[tokio::test]
async fn migrations_that_stop_halfway() {
    let server = Server::new().await;
    let db = &server.db;
    let late = Migration {
        name: "V1__late.sql",
        sql: "CREATE TABLE a (id NUMBER);\nCREATE TABLE a (id NUMBER);",
    };
    let error = db.migrate(&[late]).await.unwrap_err().to_string();
    assert!(error.contains("`V1__late.sql`, line 2: ORA-00955"), "{error}");
    let error = db.migrate(&[late]).await.unwrap_err().to_string();
    assert!(error.contains("`V1__late.sql` stopped halfway earlier"), "{error}");
    let open = Migration { name: "V1__open.sql", sql: "SELECT 1 FROM dual;\nSELECT 'a FROM dual;" };
    let error = db.migrate(&[open]).await.unwrap_err().to_string();
    assert!(error.contains("`V1__open.sql`, line 2: a text isn't closed"), "{error}");
    // A constraint that is checked at the end.
    let end = Migration { name: "V2__end.sql", sql: "INSERT INTO b VALUES (1, 2);" };
    let table = "CREATE TABLE b (id NUMBER PRIMARY KEY,
                 up NUMBER CONSTRAINT b_up REFERENCES b DEFERRABLE INITIALLY DEFERRED)";
    sql(table).execute(db).await.unwrap();
    sql("DELETE FROM queria_migrations").execute(db).await.unwrap();
    let error = db.migrate(&[end]).await.unwrap_err().to_string();
    assert!(error.contains("`V2__end.sql`, at its end: ORA-02091"), "{error}");
    let history = "SELECT COUNT(*) FROM queria_migrations";
    assert_eq!(sql(history).one::<i64>(db).await.unwrap(), 0);
    let bad = sql("INSERT INTO b VALUES (1, 2)").execute(db).await.unwrap_err();
    assert!(
        matches!(bad.kind(), Some(ErrorKind::ForeignKey(_))) && bad.violates("b_up"),
        "{bad:?}"
    );
    server.end().await;
}

#[tokio::test]
async fn check_reports_every_difference() {
    #[table("samples", cols = Wrong)]
    #[allow(dead_code)]
    struct WrongRow {
        id: String,
        code: Option<i64>,
        // Not the name that the database has.
        mixed: Option<i64>,
        day: Option<jiff::civil::Time>,
        doubled: Option<i64>,
        nothing: i64,
    }
    #[table("Samples")]
    #[allow(dead_code)]
    struct Elsewhere {
        id: uuid::Uuid,
    }
    let server = Server::new().await;
    server.db.migrate(TYPES).await.unwrap();
    let tables = [WrongRow::TABLE, Elsewhere::TABLE];
    let Err(Error::Schema(problems)) = server.db.check_schema(&tables).await else {
        panic!("it should fail");
    };
    let expected = [
        "`samples.id` is RAW(16), which isn't Text",
        "`samples.id` is in the primary key, so it needs `#[key]`",
        "`samples.code` is CHAR(3), which isn't Int",
        "`samples.code` can't be NULL, so it isn't an `Option`",
        "`samples.mixed` doesn't exist",
        "`samples.day` is DATE, which isn't Time",
        "`samples.doubled` is generated, so it needs `#[generated]`",
        "`samples.nothing` doesn't exist",
        "table `Samples` doesn't exist",
    ];
    assert_eq!(problems, expected);
    server.end().await;
}

#[test]
fn addresses_without_a_server_fail_when_used() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let db = Db::connect("oracle://nobody@127.0.0.1:1/nothing?connect_timeout=5").unwrap();
        let error = sql("SELECT 1 FROM dual").one::<i64>(&db).await.unwrap_err();
        assert!(error.to_string().starts_with("the connection failed: "), "{error}");
    });
}
