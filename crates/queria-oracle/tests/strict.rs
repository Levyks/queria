//! What must not go wrong quietly: values that change on their way, statements that read a whole
//! table for one row, and things that reach the next user of a connection. See `common` for how
//! to run them.

mod common;

use std::time::Duration;

use common::Server;
use jiff::civil::DateTime;
use queria_oracle::prelude::*;
use queria_oracle::{Error, ErrorKind};

#[table("things")]
#[derive(Clone, Debug, PartialEq)]
struct Thing {
    #[key]
    id: i64,
    number: Option<f64>,
    float: Option<f64>,
    double: Option<f64>,
    day: Option<DateTime>,
    at: Option<DateTime>,
    text: Option<String>,
    long: Option<String>,
    national: Option<String>,
}

async fn server() -> Server {
    let server = Server::new().await;
    let table = "CREATE TABLE things (id NUMBER(9) PRIMARY KEY, \"NUMBER\" NUMBER UNIQUE,
                 \"FLOAT\" FLOAT, double BINARY_DOUBLE, day DATE UNIQUE, at TIMESTAMP UNIQUE,
                 text VARCHAR2(100), \"LONG\" CLOB, national NVARCHAR2(100))";
    sql(table).execute(&server.db).await.unwrap();
    server
}

async fn text(db: &Db, query: &str) -> Vec<Option<String>> {
    sql(query).to_vec(db).await.unwrap()
}

/// The blocks of data that a statement read each time it ran.
async fn reads(server: &Server, start: &str) -> i64 {
    let admin = server.admin();
    let found = sql("SELECT ROUND(SUM(buffer_gets) / SUM(executions)) FROM v$sql
                     WHERE parsing_schema_name = :1 AND sql_text LIKE :2")
    .bind(server.name())
    .bind(format!("{start}%"))
    .one::<i64>(&admin)
    .await
    .unwrap();
    admin.close().await.unwrap();
    found
}

#[tokio::test]
#[queries]
async fn numbers_stay_as_they_are() {
    let server = server().await;
    let db = &server.db;
    insert!(Thing { id: 1, number: 0.1, float: 0.1, double: 0.1 }).run(db).await.unwrap();
    let list = [(2, Some(0.1)), (3, None), (4, Some(0.3))];
    let all = upsert!(Thing { id: t.0, number: t.1.map(|n| n + 0.1), float: t.1, double: t.1 }
                      for t in list);
    all.run(db).await.unwrap();
    upsert!(Thing { id: 2, number: 0.2, float: 0.1, double: 0.1 }).run(db).await.unwrap();
    let computed = things().filter(|t| t.id == 4).update(db, |t| {
        [
            t.number.set(case(t.id == 4, 0.7).otherwise(0.5)),
            t.float.set(case(t.day.is_null(), 0.1).otherwise(0.5)),
        ]
    });
    computed.await.unwrap();
    let shown = "SELECT TO_CHAR(\"NUMBER\") || ' ' || TO_CHAR(\"FLOAT\") || ' ' || TO_CHAR(double)
                 FROM things ORDER BY id";
    let expected = [
        ".1 .1 1.0000000000000001E-001",
        ".2 .1 1.0000000000000001E-001",
        "  ",
        ".7 .1 2.9999999999999999E-001",
    ];
    assert_eq!(text(db, shown).await, expected.map(|e| Some(e.to_owned())));
    things()
        .filter(|t| t.id == 3)
        .update(db, |t| [t.float.set(t.float.coalesce(0.1))])
        .await
        .unwrap();
    let found = things().filter(|t| t.float == 0.1).count(db).await.unwrap();
    assert_eq!(found, 4);
    server.end().await;
}

/// A time without a fraction must not take the one of another away.
#[tokio::test]
#[queries]
async fn fractions_stay() {
    let server = server().await;
    let db = &server.db;
    let whole: DateTime = "2026-01-02T03:04:05".parse().unwrap();
    let exact: DateTime = "2026-01-02T03:04:05.678901".parse().unwrap();
    insert!(Thing { id: 1, at: exact }).run(db).await.unwrap();
    insert!(Thing { id: 2 }).run(db).await.unwrap();
    let found = things().order_by(|t| t.id).select(|t| {
        (
            case(t.id == 2, whole).otherwise(t.at.coalesce(exact)),
            case(t.id == 1, t.at.coalesce(whole)).otherwise(whole),
            t.at.coalesce(whole),
            value(None::<DateTime>).coalesce(t.at.coalesce(exact)),
        )
    });
    let found = found.to_vec(db).await.unwrap();
    assert_eq!(found, [(exact, exact, exact, exact), (whole, whole, whole, exact)]);
    server.end().await;
}

/// Finding one row by a unique column takes a few blocks, and not the whole table.
#[tokio::test]
#[queries]
async fn indexes_are_used() {
    let server = server().await;
    let db = &server.db;
    let fill = "INSERT INTO things (id, \"NUMBER\", day, at, text)
                SELECT LEVEL, LEVEL / 4, DATE '2020-01-01' + LEVEL / 24,
                       CAST(DATE '2020-01-01' + LEVEL / 24 AS TIMESTAMP), RPAD('x', 90, 'x')
                FROM dual CONNECT BY LEVEL <= 50000";
    sql(fill).execute(db).await.unwrap();
    sql("BEGIN DBMS_STATS.GATHER_TABLE_STATS(USER, 'THINGS', no_invalidate => FALSE); END;")
        .execute(db)
        .await
        .unwrap();
    let start: DateTime = "2020-01-01T00:00:00".parse().unwrap();
    let hour = |n: i64| start.checked_add(jiff::Span::new().hours(n)).unwrap();
    for n in 1..20 {
        let day = upsert!(Thing { id: n, day: hour(n), text: "day" });
        day.on(|t| t.day).run(db).await.unwrap();
        let number = upsert!(Thing { id: n, number: n as f64 / 4.0, text: "number" });
        number.on(|t| t.number).run(db).await.unwrap();
        let at = upsert!(Thing { id: n, at: hour(n), text: "at" });
        at.on(|t| t.at).run(db).await.unwrap();
    }
    for column in ["\"DAY\"", "\"NUMBER\"", "\"AT\""] {
        let start = format!("MERGE INTO \"THINGS\" t1 USING (SELECT%ON (t1.{column} = n.");
        let reads = reads(&server, &start).await;
        assert!(reads < 100, "{column}: {reads}");
    }

    let hours: Vec<_> = (1..=1500).map(hour).collect();
    for (column, found) in [
        ("DAY", things().filter(|t| t.day.is_in(&hours)).count(db).await),
        ("AT", things().filter(|t| t.at.is_in(&hours)).count(db).await),
    ] {
        assert_eq!(found.unwrap(), 1500, "{column}");
    }
    // A fraction only fits a `TIMESTAMP`, and must be looked at.
    let half = |at: &DateTime| at.checked_add(jiff::Span::new().milliseconds(500)).unwrap();
    let halves: Vec<_> = hours.iter().map(half).chain([hours[0]]).collect();
    assert_eq!(things().filter(|t| t.day.is_in(&halves)).count(db).await.unwrap(), 1);
    assert_eq!(things().filter(|t| t.at.is_in(&halves)).count(db).await.unwrap(), 1);
    sql("UPDATE things SET at = at + INTERVAL '0.5' SECOND").execute(db).await.unwrap();
    assert_eq!(things().filter(|t| t.at.is_in(&halves)).count(db).await.unwrap(), 1500);
    let few: Vec<_> = (1..=1500).map(|n| hour(1_000_000 + n)).collect();
    assert_eq!(things().filter(|t| t.day.is_in(&few) && t.id > 0).count(db).await.unwrap(), 0);
    let blocks =
        reads(&server, "SELECT COUNT(*) FROM \"THINGS\" t1 WHERE t1.\"DAY\" IN (SELECT %\"ID\"")
            .await;
    assert!(blocks < 5000, "{blocks}");
    server.end().await;
}

/// Several connections that find out at once that a value needs a longer place.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[queries]
async fn learning_at_once() {
    let server = server().await;
    let long = "é".repeat(40_000);
    for round in 0..3 {
        let db = Db::connect(&server.url).unwrap();
        let ready = std::sync::Arc::new(tokio::sync::Barrier::new(4));
        let tasks: Vec<_> = (0..4)
            .map(|task| {
                let (db, long, ready) = (db.clone(), long.clone(), ready.clone());
                tokio::spawn(async move {
                    // Each has a connection already.
                    let tx = db.begin().await.unwrap();
                    ready.wait().await;
                    let id = round * 10 + task;
                    let made = insert!(Thing { id, long: &long }).returning(|t| (t.id, t.long));
                    let made = made.one(&tx).await.unwrap();
                    tx.commit().await.unwrap();
                    assert!(made == (id, Some(long)));
                })
            })
            .collect();
        for task in tasks {
            task.await.unwrap();
        }
        let id = round * 10 + 9;
        let again = insert!(Thing { id, long: &long }).returning(|t| t.long).one(&db).await;
        assert!(again.unwrap() == Some(long.clone()));
        db.close().await.unwrap();
    }
    server.end().await;
}

#[tokio::test]
#[queries]
async fn many_rows_come_back() {
    let server = server().await;
    let db = &server.db;
    let fill = "INSERT INTO things (id, text) SELECT LEVEL, 't' || LEVEL FROM dual CONNECT BY LEVEL <= 9000";
    sql(fill).execute(db).await.unwrap();
    for count in [1500, 2750, 4000, 6500, 9000] {
        let some = things().filter(|t| t.id <= count).returning(|t| (t.id, t.text, t.double));
        let mut some = some.update(db, |t| [t.double.set(t.id.to_float())]).await.unwrap();
        some.sort_by_key(|t| t.0);
        assert_eq!(some.len() as i64, count);
        assert!(
            some.iter()
                .zip(1..)
                .all(|(t, id)| { *t == (id, Some(format!("t{id}")), Some(id as f64)) })
        );
    }
    server.end().await;
}

/// What a block or a procedure changes stays on its connection, and mustn't reach the next user.
#[tokio::test]
async fn blocks_leave_nothing() {
    let server = server().await;
    let db = &server.single();
    let admin = server.admin();
    let name = server.name();
    let context = format!("{name}_c");
    sql(format!("CREATE CONTEXT {context} USING {name}.enter")).execute(&admin).await.unwrap();
    let procedure = format!(
        "CREATE PROCEDURE enter(who VARCHAR2) AS BEGIN
             IF who IS NOT NULL THEN DBMS_SESSION.SET_CONTEXT('{context}', 'who', who); END IF;
         END;"
    );
    sql(procedure).execute(db).await.unwrap();
    let state = format!(
        "SELECT SYS_CONTEXT('{context}', 'who') || '|' || SYS_CONTEXT('USERENV', 'CLIENT_IDENTIFIER')
             || '|' || SYS_CONTEXT('USERENV', 'MODULE') || '|' || SYS_CONTEXT('USERENV', 'ACTION')
             || '|' || SYS_CONTEXT('USERENV', 'CLIENT_INFO')
             || '|' || TO_CHAR(DATE '2026-05-06', 'MONTH D') || '|' || TO_CHAR(1234.5, 'L9G999D99')
             || '|' || SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')
             || '|' || (SELECT LISTAGG(parameter || value, ',') WITHIN GROUP (ORDER BY parameter)
                        FROM nls_session_parameters) FROM dual"
    );
    let session = "SELECT TO_NUMBER(SYS_CONTEXT('USERENV', 'SID')) FROM dual";
    let before = text(db, &state).await;
    for (block, stays) in [
        ("BEGIN NULL; END;", true),
        ("CALL enter(NULL)", true),
        ("BEGIN DBMS_SESSION.SET_IDENTIFIER('ann'); END;", true),
        (
            "BEGIN DBMS_APPLICATION_INFO.SET_MODULE('m', 'a'); DBMS_APPLICATION_INFO.SET_CLIENT_INFO('i'); END;",
            true,
        ),
        ("BEGIN EXECUTE IMMEDIATE 'ALTER SESSION SET NLS_DATE_LANGUAGE = GERMAN'; END;", false),
        ("BEGIN set_all; END;", true),
        ("CALL enter('ann')", false),
    ] {
        if block.contains("set_all") {
            let all = "CREATE OR REPLACE PROCEDURE set_all AS BEGIN
                EXECUTE IMMEDIATE 'ALTER SESSION SET NLS_LANGUAGE = GERMAN NLS_TERRITORY = GERMANY';
                EXECUTE IMMEDIATE 'ALTER SESSION SET NLS_CURRENCY = ''x'' NLS_CALENDAR = ''Thai Buddha''';
                EXECUTE IMMEDIATE 'ALTER SESSION SET NLS_LENGTH_SEMANTICS = CHAR';
                EXECUTE IMMEDIATE 'ALTER SESSION SET CURRENT_SCHEMA = SYS';
            END;";
            sql(all).execute(&server.db).await.unwrap();
        }
        let sid: i64 = sql(session).one(db).await.unwrap();
        sql(block).execute(db).await.unwrap();
        assert_eq!(text(db, &state).await, before, "{block}");
        if stays {
            assert_eq!(sql(session).one::<i64>(db).await.unwrap(), sid, "{block}");
        }
    }
    let role = format!("{name}_r");
    for change in [format!("CREATE ROLE {role}"), format!("GRANT {role} TO {name}")] {
        sql(change).execute(&admin).await.unwrap();
    }
    let roles = "SELECT COUNT(*) FROM session_roles";
    let some = Db::connect(&format!("{}?pool_max=1", server.url)).unwrap();
    let had: i64 = sql(roles).one(&some).await.unwrap();
    assert!(had > 0);
    let none = "DECLARE p VARCHAR2(9) := 'NONE'; BEGIN DBMS_SESSION.SET_ROLE(p); END;";
    sql(none).execute(&some).await.unwrap();
    assert_eq!(sql(roles).one::<i64>(&some).await.unwrap(), had);

    // Serializable transactions would fail when somebody else changes the row.
    let strict = "CREATE PROCEDURE strict AS BEGIN
                  EXECUTE IMMEDIATE 'ALTER SESSION SET ISOLATION_LEVEL = SERIALIZABLE'; END;";
    sql(strict).execute(&server.db).await.unwrap();
    insert_one(&server.db).await;
    sql("CALL strict()").execute(db).await.unwrap();
    let tx = db.begin().await.unwrap();
    things().filter(|t| t.id.eq(2)).update(&tx, |t| [t.text.set("x")]).await.unwrap();
    things().filter(|t| t.id.eq(1)).update(&server.db, |t| [t.text.set("y")]).await.unwrap();
    things().filter(|t| t.id.eq(1)).update(&tx, |t| [t.text.set("z")]).await.unwrap();
    tx.commit().await.unwrap();

    some.close().await.unwrap();
    db.clone().close().await.unwrap();
    for change in [format!("DROP CONTEXT {context}"), format!("DROP ROLE {role}")] {
        // Other tests make and drop users at the same time, which can be a deadlock.
        while let Err(e) = sql(change.clone()).execute(&admin).await {
            assert!(e.to_string().starts_with("ORA-00060"), "{e}");
        }
    }
    admin.close().await.unwrap();
    server.end().await;
}

async fn insert_one(db: &Db) {
    sql("INSERT INTO things (id) SELECT LEVEL FROM dual CONNECT BY LEVEL <= 2")
        .execute(db)
        .await
        .unwrap();
}

/// Contexts that a trigger sets when somebody logs in are no reason to close the connection.
#[tokio::test]
async fn contexts_of_a_login() {
    let server = server().await;
    let admin = server.admin();
    let name = server.name();
    let context = format!("{name}_l");
    for change in [
        format!("CREATE CONTEXT {context} USING {name}.enter"),
        format!(
            "CREATE PROCEDURE {name}.enter AS BEGIN DBMS_SESSION.SET_CONTEXT('{context}', 'a', 'b'); END;"
        ),
        format!(
            "CREATE TRIGGER {name}.logs_on AFTER LOGON ON {name}.SCHEMA BEGIN {name}.enter; END;"
        ),
    ] {
        sql(change).execute(&admin).await.unwrap();
    }
    let db = server.single();
    let session = "SELECT TO_NUMBER(SYS_CONTEXT('USERENV', 'SID')) FROM dual";
    let before: i64 = sql(session).one(&db).await.unwrap();
    let context_now = format!("SELECT SYS_CONTEXT('{context}', 'a') FROM dual");
    for _ in 0..3 {
        sql("BEGIN NULL; END;").execute(&db).await.unwrap();
        assert_eq!(sql(session).one::<i64>(&db).await.unwrap(), before);
        assert_eq!(text(&db, &context_now).await, [Some("b".to_owned())]);
    }
    db.close().await.unwrap();
    sql(format!("DROP CONTEXT {context}")).execute(&admin).await.unwrap();
    admin.close().await.unwrap();
    server.end().await;
}

#[table("groups", cols = Groups)]
#[derive(Clone, Debug, PartialEq)]
struct Group {
    #[key]
    id: i64,
    #[belongs_to(Group, one = above, many = below)]
    parent: Option<i64>,
    name: String,
}

/// Tables that another program changes at the same time.
#[tokio::test]
#[queries]
async fn others_change_tables() {
    let server = server().await;
    let db = &Db::connect(&server.url).unwrap();
    let other = &server.db;
    let change = async |text: &str| {
        sql(text).execute(other).await.unwrap();
    };
    change("CREATE TABLE groups (id NUMBER(9) PRIMARY KEY, parent NUMBER(9), name VARCHAR2(50) NOT NULL)").await;
    change("CREATE TABLE lasting (id NUMBER(9))").await;
    change("INSERT INTO lasting VALUES (1)").await;
    change("INSERT INTO groups SELECT LEVEL, NULLIF(LEVEL - 1, 0), 'g' FROM dual CONNECT BY LEVEL <= 3").await;
    tokio::time::sleep(Duration::from_secs(6)).await;

    // The statement is ready, with columns that aren't there any more.
    change("ALTER TABLE things ADD (extra CLOB)").await;
    insert!(Thing { id: 1, long: "x" }).run(other).await.unwrap();
    tokio::time::sleep(Duration::from_secs(6)).await;
    let all = "SELECT * FROM things";
    assert_eq!(sql(all).to_vec::<(i64,)>(db).await.unwrap().len(), 1);
    change("ALTER TABLE things DROP (extra)").await;
    change("ALTER TABLE things ADD (more NUMBER)").await;
    for _ in 0..2 {
        let read = db.read(async |tx| sql(all).to_vec::<(i64,)>(&tx).await);
        assert_eq!(read.await.unwrap().len(), 1);
    }

    // The second table is new, so the transaction that started can't read it.
    change("CREATE TABLE recent AS SELECT id FROM groups").await;
    let late = db.read(async |tx| {
        sql("SELECT id FROM lasting").one::<i64>(&tx).await?;
        sql("SELECT COUNT(*) FROM recent").one::<i64>(&tx).await
    });
    match late.await {
        // 11g knows that the table is older than the transaction.
        Ok(count) => assert_eq!(count, 3),
        Err(e) => assert_eq!(e.kind(), Some(&ErrorKind::Conflict)),
    }
    server.end().await;
    db.clone().close().await.unwrap();
}

#[table("parents")]
#[derive(Clone, Debug, PartialEq)]
struct Parent {
    #[key]
    id: i64,
}
#[table("children")]
#[derive(Clone, Debug, PartialEq)]
struct Child {
    #[key]
    id: i64,
    #[belongs_to(Parent, many = kids)]
    parent_id: i64,
}

/// `with_many` has two statements, and starts over as a whole.
#[tokio::test]
#[queries]
async fn with_many_starts_over() {
    let server = Server::new().await;
    let db = &Db::connect(&server.url).unwrap();
    let other = &server.db;
    let parent =
        ["CREATE TABLE parents (id NUMBER(9) PRIMARY KEY)", "INSERT INTO parents VALUES (1)"];
    let child = [
        "CREATE TABLE children (id NUMBER(9) PRIMARY KEY, parent_id NUMBER(9))",
        "INSERT INTO children VALUES (2, 1)",
    ];
    for text in parent {
        sql(text).execute(other).await.unwrap();
    }
    tokio::time::sleep(Duration::from_secs(6)).await;
    for text in child {
        sql(text).execute(other).await.unwrap();
    }
    let both = parents().with_many(|p| p.kids()).to_vec(db).await.unwrap();
    assert_eq!(both, [(Parent { id: 1 }, vec![Child { id: 2, parent_id: 1 }])]);
    server.end().await;
    db.clone().close().await.unwrap();
}

/// A client may have made tables, and a block too. Both are done some time after they started.
#[tokio::test]
async fn tables_made_elsewhere_in_the_pool() {
    let server = Server::new().await;
    let db = &server.db;
    sql("CREATE TABLE lasting (id NUMBER(9))").execute(db).await.unwrap();
    sql("INSERT INTO lasting VALUES (1)").execute(db).await.unwrap();
    tokio::time::sleep(Duration::from_secs(6)).await;
    let read = async |table: &str| {
        db.read(async |tx| {
            sql("SELECT id FROM lasting").one::<i64>(&tx).await?;
            sql(format!("SELECT COUNT(*) FROM {table}")).one::<i64>(&tx).await
        })
        .await
        .unwrap()
    };
    let make = |table: &str| format!("CREATE TABLE {table} (id NUMBER(9))");
    let client = db.client().await.unwrap();
    tokio::time::sleep(Duration::from_secs(6)).await;
    client.execute(&make("by_client"), &[]).await.unwrap();
    drop(client);
    assert_eq!(read("by_client").await, 0);
    // Every version can wait like this, and without a privilege.
    let slow = format!(
        "DECLARE t DATE := SYSDATE + 7 / 86400;
         BEGIN WHILE SYSDATE < t LOOP NULL; END LOOP; EXECUTE IMMEDIATE '{}'; END;",
        make("by_block")
    );
    sql(slow).execute(db).await.unwrap();
    assert_eq!(read("by_block").await, 0);
    server.end().await;
}

#[tokio::test]
#[queries]
async fn groups_by_conditions_and_queries() {
    let server = server().await;
    let db = &server.db;
    for (id, text) in [(1, "a"), (2, "a"), (3, "b")] {
        insert!(Thing { id, text }).run(db).await.unwrap();
    }
    let grouped = things()
        .group_by(|t| t.text == "a")
        .order_by(|g| g.key)
        .select(|g| (g.key.clone(), g.count()));
    assert_eq!(grouped.to_vec(db).await.unwrap(), [(false, 1), (true, 2)]);
    let having = things().group_by(|t| (t.text == "a", t.id > 2)).filter(|g| g.key.0 == true);
    let having = having.select(|g| (g.key.clone(), g.max(|t| t.id))).to_vec(db).await.unwrap();
    assert_eq!(having, [((true, false), 2)]);
    // A query in a key or an aggregate either works or is explained.
    sql("CREATE TABLE groups (id NUMBER(9) PRIMARY KEY, parent NUMBER(9), name VARCHAR2(9))")
        .execute(db)
        .await
        .unwrap();
    for (id, parent) in [(1, None), (2, Some(1)), (3, Some(1))] {
        insert!(Group { id, parent, name: "g" }).run(db).await.unwrap();
    }
    let explained = |e: Error| assert!(matches!(e, Error::Unsupported(_)), "{e}");
    let key = groups().group_by(|g| g.below().count()).select(|g| g.count());
    match key.to_vec(db).await {
        Ok(counts) => assert_eq!(counts.iter().sum::<i64>(), 3),
        Err(e) => explained(e),
    }
    let sum = groups().totals().select(|t| t.sum(|g| g.below().count()));
    match sum.one(db).await {
        Ok(sum) => assert_eq!(sum, Some(2)),
        Err(e) => explained(e),
    }
    server.end().await;
}

#[tokio::test]
#[queries]
async fn empty_texts_in_functions() {
    let server = server().await;
    let db = &server.db;
    insert!(Thing { id: 1, text: "Abc", long: "Abc" }).run(db).await.unwrap();
    insert!(Thing { id: 2 }).run(db).await.unwrap();
    let count = async |query: Query<Things>| query.count(db).await;
    assert_eq!(count(things().filter(|t| t.text.contains_ignore_case(""))).await.unwrap(), 1);
    assert_eq!(count(things().filter(|t| t.long.contains_ignore_case(""))).await.unwrap(), 1);
    assert_eq!(count(things().filter(|t| t.text.starts_with_ignore_case(""))).await.unwrap(), 1);
    assert_eq!(count(things().filter(|t| t.text.contains_ignore_case("BC"))).await.unwrap(), 1);
    assert_eq!(count(things().filter(|t| t.text.eq_ignore_case("aBC"))).await.unwrap(), 1);
    let refused = |e: Error| assert!(e.to_string().contains("as NULL"), "{e}");
    refused(count(things().filter(|t| t.text.eq_ignore_case(""))).await.unwrap_err());
    let one = || things().filter(|t| t.id == 1);
    refused(
        one().update(db, |t| [t.text.set(case(t.id == 1, "").otherwise("x"))]).await.unwrap_err(),
    );
    refused(one().update(db, |t| [t.text.set(t.text.coalesce(""))]).await.unwrap_err());
    let stored = upsert!(Thing { id: 1, text: case(value(1_i64).is_in([1]), "x").otherwise("") });
    refused(stored.run(db).await.unwrap_err());
    // This would find nothing, though a missing text isn't "a" either.
    refused(count(things().filter(|t| !(t.text.coalesce("") == "a"))).await.unwrap_err());
    server.end().await;
}

/// Oracle allows any number of keys that are all NULL, and takes two for the same that have
/// something else in common.
#[tokio::test]
#[queries]
async fn upserts_with_nulls() {
    #[table("places")]
    #[derive(Clone, Debug, PartialEq)]
    struct Place {
        #[key]
        #[generated]
        id: i64,
        a: Option<i64>,
        b: Option<String>,
        c: Option<i64>,
        runs: i64,
    }
    let server = Server::new().await;
    let db = &server.db;
    let create =
        "CREATE TABLE places (id NUMBER GENERATED ALWAYS AS IDENTITY PRIMARY KEY, a NUMBER(9),
                  b VARCHAR2(9), c NUMBER(9) UNIQUE, runs NUMBER(9) NOT NULL, UNIQUE (a, b))";
    server.make(create).await;
    for runs in [1, 2, 3] {
        let list = [(Some(1), None), (Some(1), Some("x")), (None, Some("x")), (None, None)];
        let list = list.map(|(a, b): (Option<i64>, Option<&str>)| (a, b));
        let all = upsert!(Place { a: p.0, b: p.1, runs } for p in list);
        all.on(|p| (p.a, p.b)).run(db).await.unwrap();
    }
    let found =
        places().order_by(|p| p.id).select(|p| (p.a, p.b, p.runs)).to_vec(db).await.unwrap();
    let x = || Some("x".to_owned());
    let expected = [
        (Some(1), None, 3),
        (Some(1), x(), 3),
        (None, x(), 3),
        (None, None, 1),
        (None, None, 2),
        (None, None, 3),
    ];
    assert_eq!(found, expected);
    for runs in [7, 8] {
        upsert!(Place { c: None, runs }).on(|p| p.c).run(db).await.unwrap();
        upsert!(Place { c: 5, runs }).on(|p| p.c).run(db).await.unwrap();
    }
    assert_eq!(places().filter(|p| p.runs == 7).count(db).await.unwrap(), 1);
    assert_eq!(places().filter(|p| p.c == 5).select(|p| p.runs).one(db).await.unwrap(), 8);
    server.end().await;
}

/// Each finds its row by the key, and doesn't read the whole table. It has its rows before the
/// first upsert, as Oracle keeps a plan for a while that it made for an empty table.
#[tokio::test]
async fn upserts_with_nulls_use_the_key() {
    #[table("spots")]
    #[derive(Clone, Debug, PartialEq)]
    struct Spot {
        #[key]
        #[generated]
        id: i64,
        a: Option<i64>,
        b: Option<String>,
        runs: i64,
    }
    let server = Server::new().await;
    let db = &server.db;
    let create =
        "CREATE TABLE spots (id NUMBER GENERATED ALWAYS AS IDENTITY PRIMARY KEY, a NUMBER(9),
                  b VARCHAR2(9), runs NUMBER(9) NOT NULL, UNIQUE (a, b))";
    server.make(create).await;
    for text in [
        "INSERT INTO spots (a, b, runs)
         SELECT LEVEL, DECODE(MOD(LEVEL, 2), 0, 'y'), 0 FROM dual CONNECT BY LEVEL <= 50000",
        "BEGIN DBMS_STATS.GATHER_TABLE_STATS(USER, 'SPOTS'); END;",
    ] {
        sql(text).execute(db).await.unwrap();
    }
    for a in 100..140 {
        let b = (a % 2 == 0).then_some("y");
        upsert!(Spot { a, b, runs: 1 }).on(|s| (s.a, s.b)).run(db).await.unwrap();
    }
    assert_eq!(spots().filter(|s| s.runs.eq(1)).count(db).await.unwrap(), 40);
    assert_eq!(spots().count(db).await.unwrap(), 50_000);
    let reads = reads(&server, "MERGE INTO \"SPOTS\"").await;
    assert!(reads < 50, "{reads}");
    server.end().await;
}

/// The database would fill in a key that exists already.
#[tokio::test]
#[queries]
async fn keys_with_defaults() {
    #[table("options", cols = Options)]
    #[derive(Clone, Debug, PartialEq)]
    struct Choice {
        #[key]
        #[default]
        name: String,
        value: i64,
    }
    let server = Server::new().await;
    let db = &server.db;
    sql("CREATE TABLE options (name VARCHAR2(9) DEFAULT 'usual' PRIMARY KEY, value NUMBER(9) NOT NULL)")
        .execute(db)
        .await
        .unwrap();
    insert!(Choice { value: 1 }).run(db).await.unwrap();
    let ignored = insert!(Choice { value: 2 }).or_ignore().run(db).await.unwrap_err();
    assert!(ignored.to_string().contains("`name`"), "{ignored}");
    assert!(upsert!(Choice { value: 2 }).run(db).await.is_err());
    assert_eq!(options().one(db).await.unwrap().value, 1);
    assert_eq!(insert!(Choice { name: "usual", value: 2 }).or_ignore().run(db).await.unwrap(), 0);
    server.end().await;
}

#[table("users", cols = Users)]
#[allow(dead_code)]
struct User {
    #[key]
    id: i64,
}
#[table("Users", cols = OtherUsers)]
#[allow(dead_code)]
struct OtherUser {
    #[key]
    code: String,
    #[belongs_to(User)]
    user_id: Option<i64>,
}

#[tokio::test]
async fn names_that_differ_in_case() {
    let server = Server::new().await;
    let db = &server.db;
    for text in [
        "CREATE TABLE users (id NUMBER(9) PRIMARY KEY)",
        "CREATE TABLE \"Users\" (code VARCHAR2(9) PRIMARY KEY, user_id NUMBER(9) REFERENCES users(id))",
    ] {
        sql(text).execute(db).await.unwrap();
    }
    db.check_schema(&[User::TABLE, OtherUser::TABLE]).await.unwrap();
    let schema = db.schema().await.unwrap();
    let columns = |name: &str| -> Vec<_> {
        let table = schema.tables.values().find(|t| t.name == name).unwrap();
        table.columns.iter().map(|c| c.name.clone()).collect()
    };
    assert_eq!(columns("users"), ["id"]);
    assert_eq!(columns("Users"), ["code", "user_id"]);
    server.end().await;
}

/// The reason of a failure, and not what it made impossible.
#[tokio::test]
async fn tables_made_inside_nested() {
    let server = server().await;
    let db = &server.db;
    let result = db
        .write(async |tx| {
            let part = tx.nested(async |tx| {
                sql("CREATE TABLE inside (id NUMBER)").execute(&tx).await?;
                Err::<(), _>(Error::other("my own"))
            });
            part.await
        })
        .await;
    assert_eq!(result.unwrap_err().to_string(), "my own");
    // Going on would save something else than the closure thinks.
    let result = db
        .write(async |tx| {
            sql("INSERT INTO things (id) VALUES (1)").execute(&tx).await?;
            let part = tx.nested(async |tx| {
                sql("CREATE TABLE inside_2 (id NUMBER)").execute(&tx).await?;
                Err::<(), _>(Error::other("my own"))
            });
            assert_eq!(part.await.unwrap_err().to_string(), "my own");
            sql("INSERT INTO things (id) VALUES (2)").execute(&tx).await.map(drop)
        })
        .await;
    let text = result.unwrap_err().to_string();
    assert!(text.contains("couldn't be undone: ") && text.contains("ORA-01086"), "{text}");
    assert_eq!(things().filter(|t| t.id.eq(2)).count(db).await.unwrap(), 0);
    server.end().await;
}

/// The largest numbers, in a column of `JSON`.
#[tokio::test]
#[queries]
async fn numbers_in_json() {
    #[table("docs")]
    #[derive(Clone, Debug, PartialEq)]
    struct Doc {
        #[key]
        id: i64,
        meta: serde_json::Value,
    }
    let server = Server::new().await;
    let db = &server.db;
    let meta = server.json("meta").await;
    let table = format!("CREATE TABLE docs (id NUMBER(9) PRIMARY KEY, {meta})");
    sql(table).execute(db).await.unwrap();
    let list = [f64::MAX, f64::MIN, 1e-100, 1e300, 0.1, 1e-7, 123_456_789.125];
    for (id, number) in (0..).zip(list) {
        let meta = serde_json::json!({ "n": number });
        match insert!(Doc { id, meta: &meta }).run(db).await {
            // Oracle 21 keeps every number of a JSON as a `NUMBER`.
            Err(e) if e.to_string().starts_with("ORA-01426") => continue,
            other => assert_eq!(other.unwrap(), 1),
        }
        let back = docs().filter(|d| d.id == id).one(db).await.unwrap();
        assert_eq!(back.meta["n"].as_f64(), Some(number));
    }
    server.end().await;
}

/// A value that can't be read isn't NULL.
#[tokio::test]
async fn types_without_a_match() {
    let server = Server::new().await;
    let db = &server.db;
    for value in ["SYS.ODCINUMBERLIST(1, 2)", "BFILENAME('NO', 'x')"] {
        let found = sql(format!("SELECT {value} FROM dual")).one::<Option<i64>>(db).await;
        assert!(matches!(found, Err(Error::Unsupported(_))), "{value}: {found:?}");
    }
    assert_eq!(sql("SELECT 7 FROM dual").one::<i64>(db).await.unwrap(), 7);
    server.end().await;
}
