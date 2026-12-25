//! Ways to lose data or to spoil a connection for its next user. See `common` for how to
//! run them.

mod common;

use std::time::Duration;

use common::Server;
use queria_postgres::prelude::*;
use queria_postgres::{Error, Migration};

const MIGRATIONS: &[Migration] = &[Migration {
    name: "V1__notes.sql",
    sql: "CREATE EXTENSION citext;
          CREATE TYPE mood AS ENUM ('good', 'bad');
          CREATE TYPE size AS ENUM ('small');
          CREATE TABLE notes (
              id integer PRIMARY KEY, body text NOT NULL, tag text UNIQUE, mood mood, size size,
              mail citext, address inet, names varchar(10)[], ratio real
          );",
}];

#[derive(Clone, Copy, Debug, PartialEq, SqlEnum)]
#[sql(type = "mood", rename_all = "lowercase")]
enum Mood {
    Good,
    Bad,
}

#[derive(Clone, Copy, Debug, PartialEq, SqlEnum)]
#[sql(type = "size", rename_all = "lowercase")]
enum Size {
    Small,
}

#[table("notes")]
#[derive(Clone, Debug, PartialEq)]
struct Note {
    #[key]
    id: i64,
    body: String,
    tag: Option<String>,
    mood: Option<Mood>,
    size: Option<Size>,
    mail: Option<String>,
    address: Option<String>,
    names: Option<Vec<String>>,
    ratio: Option<f64>,
}

async fn server(name: &str) -> Server {
    let server = Server::new(name).await;
    server.db.migrate(MIGRATIONS).await.unwrap();
    server
}

/// A pool of one connection, so that every call gets the same.
fn single(server: &Server) -> Db {
    Db::connect(&format!("{}?pool_max=1", server.url)).unwrap()
}

async fn pid(db: &Db) -> i64 {
    sql("SELECT pg_backend_pid()").one(db).await.unwrap()
}

#[queries]
fn note(id: i64) -> Query<Notes> {
    notes().filter(|n| n.id == id)
}

/// The driver looks up unknown types with prepared statements of its own.
#[tokio::test]
async fn new_types_after_a_reset() {
    let server = server("types_reset").await;
    let db = single(&server);
    insert!(Note { id: 1, body: "", mood: Mood::Good }).run(&db).await.unwrap();
    let before = pid(&db).await;
    sql("SET statement_timeout = 5000").execute(&db).await.unwrap();
    insert!(Note { id: 2, body: "", size: Size::Small }).run(&db).await.unwrap();
    assert_eq!(pid(&db).await, before);
    // Even someone who removes them costs only the connection.
    sql("DEALLOCATE ALL").execute(&db).await.unwrap();
    let bad = notes().filter(|n| n.mood.is_in([Mood::Bad]));
    let _ = bad.clone().count(&db).await;
    assert_eq!(bad.count(&db).await.unwrap(), 0);
    db.close().await.unwrap();
    server.end().await;
}

/// `COMMIT` must not look successful when the server had to undo everything.
#[tokio::test]
async fn cancelled_calls_are_never_saved_silently() {
    let server = server("cancelled").await;
    let db = &server.db;
    let other = db.begin().await.unwrap();
    insert!(Note { id: 5, body: "other" }).run(&other).await.unwrap();
    let told = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saved = db.write(async |tx| {
        let told = told.clone();
        tx.after_commit(move || told.store(true, std::sync::atomic::Ordering::Relaxed));
        insert!(Note { id: 1, body: "a" }).run(&tx).await?;
        // Waits for the other transaction, and is given up.
        let slow = insert!(Note { id: 5, body: "b" });
        let _ = tokio::time::timeout(Duration::from_millis(300), slow.run(&tx)).await;
        Ok(())
    });
    let (saved, ()) = tokio::join!(saved, async {
        tokio::time::sleep(Duration::from_millis(600)).await;
        other.commit().await.unwrap();
    });
    assert!(saved.unwrap_err().to_string().contains("cancelled"));
    assert!(!told.load(std::sync::atomic::Ordering::Relaxed));
    assert_eq!(notes().count(db).await.unwrap(), 1);

    // A result that fails after the part that was read.
    let saved = db
        .write(async |tx| {
            insert!(Note { id: 2, body: "a" }).run(&tx).await?;
            let rows = sql("SELECT 1 / (3 - i) FROM generate_series(1, 5000) i");
            let _: Option<i64> = rows.first(&tx).await?;
            Ok(())
        })
        .await;
    assert!(saved.is_err());
    assert_eq!(notes().count(db).await.unwrap(), 1);
    server.end().await;
}

#[tokio::test]
#[queries]
async fn calls_at_the_same_time_dont_mix() {
    let server = server("same_time").await;
    let db = &server.db;
    insert!(Note { id, body: "x" } for id in 1..=2).run(db).await.unwrap();
    db.write(async |tx| {
        let (several, one) = tokio::join!(
            notes().filter(|n| n.body == "x").update_one(&tx, |n| [n.body.set("y")]),
            insert!(Note { id: 3, body: "z" }).run(&tx)
        );
        assert!(matches!(several, Err(Error::TooManyRows)));
        assert_eq!(one?, 1);
        let (a, b) = tokio::join!(
            insert!(Note { id, body: "a" } for id in 10..13).run(&tx),
            insert!(Note { id, body: "b" } for id in 20..23).run(&tx)
        );
        assert_eq!((a?, b?), (3, 3));
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(notes().filter(|n| n.body == "z").count(db).await.unwrap(), 1);
    assert_eq!(notes().count(db).await.unwrap(), 9);
    server.end().await;
}

/// Settings and locks that a `SELECT` leaves on the connection.
#[tokio::test]
async fn functions_that_change_the_session() {
    let server = server("session").await;
    let db = single(&server);
    let before = pid(&db).await;
    let set = sql("SELECT set_config('app.tenant', $1, false)").bind("ann");
    let _: String = set.one(&db).await.unwrap();
    let left: Option<String> =
        sql("SELECT current_setting('app.tenant', true)").one(&db).await.unwrap();
    assert_eq!(left.unwrap_or_default(), "");
    for _ in 0..2 {
        // Also when the statement was prepared before.
        sql("SELECT pg_advisory_lock($1)::text").bind(7).one::<String>(&db).await.unwrap();
        let held: i64 = sql(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND pid = pg_backend_pid()",
        )
        .one(&db)
        .await
        .unwrap();
        assert_eq!(held, 0);
    }
    assert_eq!(pid(&db).await, before);
    db.close().await.unwrap();
    server.end().await;
}

/// Raw SQL that has more rows than were asked for doesn't cost the connection.
#[tokio::test]
async fn first_keeps_the_connection() {
    let server = server("first").await;
    let db = single(&server);
    let before = pid(&db).await;
    for _ in 0..3 {
        let first: Option<i64> = sql("SELECT generate_series(1, 50)").first(&db).await.unwrap();
        assert_eq!(first, Some(1));
    }
    assert_eq!(pid(&db).await, before);
    db.close().await.unwrap();
    server.end().await;
}

#[tokio::test]
#[queries]
async fn tables_that_change() {
    let server = server("changes").await;
    let db = &single(&server);
    let other = &server.db;
    let add = |ids: std::ops::Range<i64>| insert!(Note { id, body: "x" } for id in ids);
    add(1..2).returning(|n| n.body).to_vec(db).await.unwrap();
    sql("ALTER TABLE notes ALTER body TYPE varchar(20)").execute(other).await.unwrap();
    // A statement for two rows and the old one for one: nothing may be returned twice.
    let made = add(2..5).returning(|n| (n.id, n.body)).to_vec(db).await.unwrap();
    assert_eq!(made.len(), 3);
    let made = add(5..6).returning(|n| n.body).to_vec(db).await.unwrap();
    assert_eq!(made, ["x"]);
    sql("ALTER TABLE notes ALTER body TYPE text").execute(other).await.unwrap();
    let made = add(6..9).returning(|n| n.body).to_vec(db).await.unwrap();
    assert_eq!(made.len(), 3);

    // Also raw SQL that doesn't begin with `SELECT`.
    let raw = async || {
        for text in ["-- all\nSELECT body FROM notes", "/* all */ (SELECT body FROM notes)"] {
            sql(text).to_vec::<String>(db).await.unwrap();
        }
    };
    raw().await;
    let kept = pid(db).await;
    sql("ALTER TABLE notes ALTER body TYPE varchar(30)").execute(other).await.unwrap();
    raw().await;
    assert_eq!(pid(db).await, kept);

    // A wider type for a parameter.
    let far = 5_000_000_000;
    assert!(note(far).count(db).await.is_err());
    assert_eq!(note(1).count(db).await.unwrap(), 1);
    sql("ALTER TABLE notes ALTER id TYPE bigint").execute(other).await.unwrap();
    assert_eq!(note(far).count(db).await.unwrap(), 0);
    let read = db.read(async |tx| {
        note(1).one(&tx).await?;
        note(2).one(&tx).await
    });
    read.await.unwrap();
    server.db.clone().close().await.unwrap();
    db.clone().close().await.unwrap();
    server.end().await;
}

/// Comparisons with NULL in mind agree with `==` about the column's type.
#[tokio::test]
#[queries]
async fn null_aware_comparisons_know_the_type() {
    let server = server("distinct").await;
    let db = &server.db;
    let one = insert!(Note {
        id: 1,
        body: "",
        mail: "Ann@x",
        address: "10.0.0.1",
        names: vec!["a".to_owned()],
        ratio: 0.1,
    });
    one.run(db).await.unwrap();
    insert!(Note { id: 2, body: "" }).run(db).await.unwrap();
    let count = async |found: Query<Notes>| found.count(db).await.unwrap();
    assert_eq!(count(notes().filter(|n| n.mail == "ann@X")).await, 1);
    assert_eq!(count(notes().filter(|n| n.mail.is_distinct_from("ann@X"))).await, 1);
    assert_eq!(count(notes().filter(|n| n.address.is_distinct_from("10.0.0.1"))).await, 1);
    let names = vec!["a".to_owned()];
    assert_eq!(count(notes().filter(|n| n.names.is_distinct_from(&names))).await, 1);
    assert_eq!(count(notes().filter(|n| n.ratio.is_distinct_from(0.1))).await, 1);
    assert_eq!(count(notes().filter(|n| n.id.is_distinct_from(5_000_000_000))).await, 2);
    let filled = notes().order_by(|n| n.id).select(|n| {
        (n.address.coalesce("::1"), n.mail.coalesce("none"), n.names.coalesce(Vec::new()))
    });
    let filled = filled.to_vec(db).await.unwrap();
    assert_eq!(filled[0], ("10.0.0.1".to_owned(), "Ann@x".to_owned(), names));
    assert_eq!(filled[1], ("::1".to_owned(), "none".to_owned(), vec![]));
    server.end().await;
}

#[tokio::test]
#[queries]
async fn upserts_report_other_conflicts() {
    let server = server("upserts").await;
    let db = &server.db;
    insert!(Note { id: 1, body: "a", tag: "t" }).run(db).await.unwrap();
    let kept = upsert!(Note { id: 1, body: "b" } keep body).run(db).await;
    kept.unwrap();
    // Not the row it looks for, but another one with the same tag.
    let clash = upsert!(Note { id: 2, body: "b", tag: "t" } keep body, tag).run(db).await;
    assert!(clash.unwrap_err().is_unique_violation());
    server.end().await;
}

#[tokio::test]
#[queries]
async fn whole_rows_that_differ() {
    let server = server("whole").await;
    let db = &server.db;
    insert!(Note { id, body: "x" } for id in 1..=3).run(db).await.unwrap();
    assert_eq!(notes().distinct().count(db).await.unwrap(), 3);
    let pairs = notes().join(notes(), |a, b| a.body == b.body).distinct();
    assert_eq!(pairs.count(db).await.unwrap(), 9);
    server.end().await;
}

#[tokio::test]
async fn a_role_ends_with_its_migration() {
    let server = server("roles").await;
    let role = format!("queria_role_{}", std::process::id());
    let one = format!("CREATE ROLE {role}; GRANT {role} TO CURRENT_USER; SET ROLE {role};");
    let two = "CREATE TABLE owned (id int);";
    let list = [
        MIGRATIONS[0],
        Migration { name: "V2__role.sql", sql: &one },
        Migration { name: "V3__owned.sql", sql: two },
    ];
    let result = server.db.migrate(&list).await;
    let owner = sql("SELECT tableowner::text FROM pg_tables WHERE tablename = 'owned'");
    let owner: Option<String> = owner.first(&server.db).await.unwrap();
    sql(format!("DROP ROLE {role}")).execute(&server.db).await.unwrap();
    result.unwrap();
    assert_ne!(owner, Some(role));
    server.end().await;
}

/// The row arrives before the server finds out that it can't keep it.
#[tokio::test]
async fn a_late_error_isnt_lost() {
    let server = server("late").await;
    let db = &server.db;
    let table = "CREATE TABLE parts (id int PRIMARY KEY, \
                 whole int REFERENCES parts DEFERRABLE INITIALLY DEFERRED)";
    sql(table).execute(db).await.unwrap();
    let add = || sql("INSERT INTO parts VALUES (1, 9) RETURNING id");
    let made: Result<Option<i64>> = add().first(db).await;
    assert!(made.is_err());
    // Everything is saved before the first of many rows is returned.
    let many = sql("INSERT INTO parts SELECT i FROM generate_series(1, 20000) i RETURNING id");
    let first: Option<i64> = many.first(db).await.unwrap();
    assert_eq!(first, Some(1));
    assert_eq!(sql("SELECT count(*) FROM parts").one::<i64>(db).await.unwrap(), 20_000);
    server.end().await;
}

#[tokio::test]
async fn calls_beside_a_nested_part() {
    let server = server("beside").await;
    let db = &server.db;
    let told = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    db.write(async |tx| {
        let note = |tx: &WriteTx, name: &'static str| {
            let told = told.clone();
            tx.after_commit(move || told.lock().unwrap().push(name));
        };
        tx.nested(async |tx| {
            note(&tx, "kept");
            tx.nested(async |tx| {
                note(&tx, "kept deeper");
                Ok::<_, Error>(())
            })
            .await
        })
        .await?;
        let (part, beside) = tokio::join!(
            tx.nested(async |tx| {
                note(&tx, "undone");
                insert!(Note { id: 1, body: "a" }).run(&tx).await?;
                tokio::time::sleep(Duration::from_millis(100)).await;
                Err::<(), _>(Error::other("no"))
            }),
            async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                note(&tx, "beside");
                insert!(Note { id: 2, body: "b" }).run(&tx).await
            }
        );
        assert!(part.is_err());
        // Refused, as it would have been undone with the part.
        assert!(beside.unwrap_err().to_string().contains("nested"));
        insert!(Note { id: 3, body: "c" }).run(&tx).await
    })
    .await
    .unwrap();
    assert_eq!(notes().select(|n| n.id).to_vec(db).await.unwrap(), [3]);
    assert_eq!(*told.lock().unwrap(), ["kept", "kept deeper", "beside"]);
    server.end().await;
}

#[tokio::test]
#[queries]
async fn prepared_statements_of_the_user() {
    let server = server("prepared").await;
    let db = &single(&server);
    let all = async |tx: ReadTx| {
        note(1).count(&tx).await?;
        notes().filter(|n| n.body == "x").count(&tx).await?;
        notes().filter(|n| n.tag == "x").count(&tx).await
    };
    db.read(all).await.unwrap();
    sql("DISCARD ALL").execute(db).await.unwrap();
    db.read(all).await.unwrap();
    for _ in 0..2 {
        sql("PREPARE mine AS SELECT 1").execute(db).await.unwrap();
    }
    db.clone().close().await.unwrap();
    server.end().await;
}

#[tokio::test]
async fn a_cancelled_read_ends_its_transaction() {
    let server = server("read").await;
    let db = &single(&server);
    let lock = || sql("SELECT pg_advisory_lock($1)::text").bind(7);
    let other = server.db.client().await.unwrap();
    other.batch_execute("SELECT pg_advisory_lock(7)").await.unwrap();
    let later = db.read(async |tx| {
        let waiting = lock().one::<String>(&tx);
        assert!(tokio::time::timeout(Duration::from_millis(200), waiting).await.is_err());
        other.batch_execute("SELECT pg_advisory_unlock(7)").await.unwrap();
        notes().count(&tx).await
    });
    assert!(later.await.unwrap_err().to_string().contains("cancelled"));
    let held =
        "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND pid = pg_backend_pid()";
    assert_eq!(sql(held).one::<i64>(db).await.unwrap(), 0);
    drop(other);
    db.clone().close().await.unwrap();
    server.end().await;
}

/// A procedure can save a part of its work before it fails.
#[tokio::test]
async fn procedures_run_once() {
    let server = server("procedures").await;
    let db = &single(&server);
    let procedure = "CREATE PROCEDURE work(fails boolean) LANGUAGE plpgsql AS $$ BEGIN
        INSERT INTO notes (id, body) SELECT count(*), 'x' FROM notes;
        COMMIT;
        IF fails THEN EXECUTE 'SELECT * FROM nowhere'; END IF;
    END $$";
    sql(procedure).execute(db).await.unwrap();
    sql("CALL work($1)").bind(false).execute(db).await.unwrap();
    sql("CALL work($1)").bind(true).execute(db).await.unwrap_err();
    assert_eq!(notes().count(db).await.unwrap(), 2);
    // Fails like a prepared statement that somebody removed.
    let other = "CREATE PROCEDURE other() LANGUAGE plpgsql AS $$ BEGIN
        INSERT INTO notes (id, body) SELECT count(*), 'x' FROM notes;
        COMMIT;
        RAISE EXCEPTION USING ERRCODE = '26000';
    END $$";
    sql(other).execute(db).await.unwrap();
    sql("CALL other()").execute(db).await.unwrap_err();
    assert_eq!(notes().count(db).await.unwrap(), 3);
    db.clone().close().await.unwrap();
    server.end().await;
}

/// Without tokio's timers a connection can't be cleaned in time, so it must not come back.
#[test]
fn a_runtime_without_timers() {
    let timers = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let server = timers.block_on(server("timers"));
    let url = format!("{}?pool_max=1", server.url);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_io().build().unwrap();
    runtime.block_on(async {
        let db = Db::connect(&url).unwrap();
        let tx = db.begin().await.unwrap();
        insert!(Note { id: 1, body: "undone" }).run(&tx).await.unwrap();
        let _: Option<i64> = sql("SELECT generate_series(1, 9)").first(&tx).await.unwrap();
        drop(tx);
        insert!(Note { id: 2, body: "saved" }).run(&db).await.unwrap();
        db.close().await.unwrap();
    });
    timers.block_on(async {
        assert_eq!(notes().select(|n| n.id).to_vec(&server.db).await.unwrap(), [2]);
        server.end().await;
    });
}

/// Only `db.write` and who called `db.begin` decide when a transaction is saved.
#[tokio::test]
async fn closures_cannot_commit() {
    let server = server("commit").await;
    let db = &server.db;
    let nested = db
        .write(async |tx| {
            insert!(Note { id: 1, body: "a" }).run(&tx).await?;
            tx.nested(async |tx| tx.commit().await).await
        })
        .await;
    assert!(nested.is_err());
    let whole = db
        .write(async |tx| {
            insert!(Note { id: 2, body: "a" }).run(&tx).await?;
            tx.commit().await
        })
        .await;
    assert!(whole.is_err());
    assert_eq!(notes().count(db).await.unwrap(), 0);
    let tx = db.begin().await.unwrap();
    insert!(Note { id: 3, body: "a" }).run(&tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(notes().count(db).await.unwrap(), 1);
    server.end().await;
}

#[tokio::test]
async fn cancelled_commands_stop_on_the_server() {
    let server = server("stop").await;
    let db = &single(&server);
    let procedure = "CREATE PROCEDURE prepare_all() LANGUAGE plpgsql AS \
                     $$ BEGIN PERFORM pg_sleep(60); END $$";
    sql(procedure).execute(db).await.unwrap();
    let slow = sql("CALL prepare_all()").execute(db);
    assert!(tokio::time::timeout(Duration::from_millis(300), slow).await.is_err());
    // Also what a client of the driver was doing.
    let client = db.client().await.unwrap();
    let slow = client.batch_execute("SELECT pg_sleep(60)");
    assert!(tokio::time::timeout(Duration::from_millis(300), slow).await.is_err());
    drop(client);
    let working = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                   AND state = 'active' AND pid <> pg_backend_pid()";
    let start = std::time::Instant::now();
    while sql(working).one::<i64>(&server.db).await.unwrap() > 0 {
        assert!(start.elapsed().as_secs() < 20, "the server is still working");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    db.clone().close().await.unwrap();
    server.end().await;
}

/// The first row of a query that would never end.
#[tokio::test]
async fn first_of_a_recursive_query() {
    let server = server("recursive").await;
    let endless =
        sql("WITH RECURSIVE t(n) AS (VALUES (1) UNION ALL SELECT n + 1 FROM t) SELECT n FROM t");
    let first = tokio::time::timeout(Duration::from_secs(10), endless.first::<i64>(&server.db));
    assert_eq!(first.await.expect("it reads only the first").unwrap(), Some(1));
    server.end().await;
}
