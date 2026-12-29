//! Ways to lose data or to spoil a connection for its next user. See `common` for how to
//! run them.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use common::Server;
use queria_oracle::prelude::*;
use queria_oracle::{Error, ErrorKind, Migration};

const MIGRATIONS: &[Migration] = &[Migration {
    name: "V1__notes.sql",
    sql: "CREATE TABLE notes (
              id NUMBER(18) PRIMARY KEY, body VARCHAR2(4000) NOT NULL, tag VARCHAR2(50) UNIQUE,
              ratio NUMBER, text CLOB
          );",
}];

#[table("notes")]
#[derive(Clone, Debug, PartialEq)]
struct Note {
    #[key]
    id: i64,
    body: String,
    tag: Option<String>,
    ratio: Option<f64>,
    text: Option<String>,
}

async fn server() -> Server {
    let server = Server::new().await;
    server.db.migrate(MIGRATIONS).await.unwrap();
    server
}

async fn session(db: &Db) -> i64 {
    sql("SELECT TO_NUMBER(SYS_CONTEXT('USERENV', 'SID')) FROM dual").one(db).await.unwrap()
}

/// `COMMIT` must not look successful when a call was given up.
#[tokio::test]
async fn cancelled_calls_are_never_saved_silently() {
    let server = server().await;
    let db = &server.db;
    let other = db.begin().await.unwrap();
    insert!(Note { id: 5, body: "other" }).run(&other).await.unwrap();
    let told = Arc::new(AtomicBool::new(false));
    let given_up = tokio::sync::Notify::new();
    let saved = db.write(async |tx| {
        let told = told.clone();
        tx.after_commit(move || told.store(true, Ordering::Relaxed));
        insert!(Note { id: 1, body: "a" }).run(&tx).await?;
        // Waits for the other transaction, and is given up.
        let slow = insert!(Note { id: 5, body: "b" });
        assert!(tokio::time::timeout(Duration::from_millis(300), slow.run(&tx)).await.is_err());
        given_up.notify_one();
        Ok(())
    });
    let (saved, ()) = tokio::join!(saved, async {
        given_up.notified().await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        other.commit().await.unwrap();
    });
    assert!(saved.unwrap_err().to_string().contains("cancelled"));
    assert!(!told.load(Ordering::Relaxed));
    assert_eq!(notes().count(db).await.unwrap(), 1);
    // The same outside a transaction, where a single statement is saved with its trip.
    let other = db.begin().await.unwrap();
    insert!(Note { id: 6, body: "other" }).run(&other).await.unwrap();
    let slow = insert!(Note { id: 6, body: "b" });
    assert!(tokio::time::timeout(Duration::from_millis(300), slow.run(db)).await.is_err());
    // Until the server was told, it could still go on.
    tokio::time::sleep(Duration::from_millis(500)).await;
    other.rollback().await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(notes().count(db).await.unwrap(), 1);
    server.end().await;
}

#[tokio::test]
#[queries]
async fn calls_at_the_same_time_dont_mix() {
    let server = server().await;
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

/// More rows than were asked for don't cost the connection.
#[tokio::test]
async fn first_keeps_the_connection() {
    let server = server().await;
    let db = &server.single();
    let before = session(db).await;
    for _ in 0..3 {
        let endless = sql("SELECT LEVEL FROM dual CONNECT BY LEVEL <= 100000000");
        assert_eq!(endless.first::<i64>(db).await.unwrap(), Some(1));
    }
    let mut seen = 0;
    let stopped = sql("SELECT LEVEL FROM dual CONNECT BY LEVEL <= 5000").each(db, |n: i64| {
        seen = n;
        if n < 2500 { Ok(()) } else { Err(Error::other("enough")) }
    });
    assert_eq!(stopped.await.unwrap_err().to_string(), "enough");
    assert_eq!(seen, 2500);
    // Also an error in the middle of a result.
    let late = sql("SELECT 1 / (3000 - LEVEL) FROM dual CONNECT BY LEVEL <= 5000");
    assert!(late.to_vec::<f64>(db).await.unwrap_err().to_string().contains("ORA-01476"));
    assert_eq!(session(db).await, before);
    db.clone().close().await.unwrap();
    server.end().await;
}

#[tokio::test]
#[queries]
async fn upserts_report_other_conflicts() {
    let server = server().await;
    let db = &server.db;
    insert!(Note { id: 1, body: "a", tag: "t" }).run(db).await.unwrap();
    upsert!(Note { id: 1, body: "b" } keep body).run(db).await.unwrap();
    // Not the row it looks for, but another one with the same tag.
    let clash = upsert!(Note { id: 2, body: "b", tag: "t" } keep body, tag).run(db).await;
    assert!(clash.unwrap_err().is_unique_violation());
    let list = [(3, "c"), (4, "t"), (5, "d")];
    let clash = upsert!(Note { id: n.0, body: "b", tag: n.1 } for n in list).run(db).await;
    assert!(clash.unwrap_err().is_unique_violation());
    assert_eq!(notes().count(db).await.unwrap(), 1);
    let kept = insert!(Note { id, body: "x" } for id in 0..5).or_ignore().run(db).await;
    assert_eq!(kept.unwrap(), 4);
    server.end().await;
}

/// `MERGE` alone fails when another transaction adds the same row at the same time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[queries]
async fn upserts_go_on_after_a_lost_race() {
    let server = server().await;
    for (first, ignore) in [(0, false), (10, true)] {
        let ids = first..first + 5;
        let other = server.db.begin().await.unwrap();
        insert!(Note { id: first + 2, body: "other" }).run(&other).await.unwrap();
        let db = server.db.clone();
        let waiting = tokio::spawn(async move {
            if ignore {
                let list = insert!(Note { id, body: "x" } for id in ids);
                list.or_ignore().run(&db).await.unwrap()
            } else {
                upsert!(Note { id, body: "x" } for id in ids).run(&db).await.unwrap();
                0
            }
        });
        // It adds two rows, and waits for the third.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!waiting.is_finished());
        other.commit().await.unwrap();
        let added = waiting.await.unwrap();
        assert_eq!(added, if ignore { 4 } else { 0 });
        let rows = notes().filter(|n| n.id >= first).order_by(|n| n.id).to_vec(&server.db).await;
        let bodies: Vec<_> = rows.unwrap().into_iter().map(|n| n.body).collect();
        assert_eq!(bodies, ["x", "x", if ignore { "other" } else { "x" }, "x", "x"]);
    }
    server.end().await;
}

/// One row at a time: with lists, servers of 19c to 23 sometimes wait forever for a block of the
/// index of a small table. With no driver involved, they do the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[queries]
async fn upserts_at_the_same_time() {
    let server = server().await;
    let next = Arc::new(AtomicI64::new(0));
    let tasks = (0..4).map(|_| {
        let (db, next) = (server.db.clone(), next.clone());
        tokio::spawn(async move {
            let mut added = 0;
            for round in 0..100 {
                // All of them get about the same keys.
                let id = next.fetch_add(1, Ordering::Relaxed) / 4;
                if round % 2 == 0 {
                    upsert!(Note { id, body: "x", ratio: 1.0 }).run(&db).await.unwrap();
                } else {
                    added += insert!(Note { id, body: "x" }).or_ignore().run(&db).await.unwrap();
                }
            }
            added
        })
    });
    let mut added = 0;
    for task in tasks.collect::<Vec<_>>() {
        added += task.await.unwrap();
    }
    assert_eq!(notes().count(&server.db).await.unwrap(), 100);
    assert!(added <= 100);
    server.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[queries]
async fn deadlocks_are_tried_again() {
    let server = server().await;
    let db = &server.db;
    insert!(Note { id, body: "x", ratio: 0.0 } for id in 1..=2).run(db).await.unwrap();
    let tries = Arc::new(AtomicI64::new(0));
    // Each has changed its first row before either goes on.
    let ready = Arc::new(tokio::sync::Barrier::new(2));
    let both = |first: i64, second: i64| {
        let (db, tries, ready) = (db.clone(), tries.clone(), ready.clone());
        tokio::spawn(async move {
            db.write(async |tx| {
                let earlier = tries.fetch_add(1, Ordering::Relaxed);
                let add = |id: i64| {
                    let one = notes().filter(|n| n.id == id);
                    one.update(&tx, |n| [n.ratio.set(n.ratio + 1.0)])
                };
                add(first).await?;
                if earlier < 2 {
                    ready.wait().await;
                }
                add(second).await
            })
            .await
        })
    };
    let (a, b) = (both(1, 2), both(2, 1));
    a.await.unwrap().unwrap();
    b.await.unwrap().unwrap();
    assert!(tries.load(Ordering::Relaxed) > 2);
    let ratios = notes().select(|n| n.ratio).to_vec(db).await.unwrap();
    assert_eq!(ratios, [Some(2.0), Some(2.0)]);

    // A transaction that goes on after losing a conflict can't be saved.
    let strict = db.clone().serializable();
    let tx = strict.begin().await.unwrap();
    assert_eq!(notes().count(&tx).await.unwrap(), 2);
    notes().filter(|n| n.id == 1).update(db, |n| [n.body.set("y")]).await.unwrap();
    let lost = notes().filter(|n| n.id == 1).update(&tx, |n| [n.body.set("z")]).await;
    assert_eq!(lost.unwrap_err().kind(), Some(&ErrorKind::Conflict));
    assert_eq!(tx.commit().await.unwrap_err().kind(), Some(&ErrorKind::Conflict));

    // An upsert that can't see the row that is in its way.
    let tries = AtomicI64::new(0);
    let upserted = strict.write(async |tx| {
        notes().count(&tx).await?;
        if tries.fetch_add(1, Ordering::Relaxed) == 0 {
            insert!(Note { id: 50, body: "theirs" }).run(db).await?;
        }
        upsert!(Note { id: 50, body: "mine" }).run(&tx).await
    });
    upserted.await.unwrap();
    assert_eq!(tries.load(Ordering::Relaxed), 2);
    let body = notes().filter(|n| n.id == 50).select(|n| n.body).one(db).await.unwrap();
    assert_eq!(body, "mine");
    server.end().await;
}

#[tokio::test]
#[queries]
async fn whole_rows_that_differ() {
    let server = server().await;
    let db = &server.db;
    insert!(Note { id, body: "x" } for id in 1..=3).run(db).await.unwrap();
    let chosen = || notes().select(|n| (n.body, n.ratio)).distinct();
    assert_eq!(chosen().count(db).await.unwrap(), 1);
    let pairs = notes().join(notes(), |a, b| a.body == b.body);
    assert_eq!(pairs.count(db).await.unwrap(), 9);
    server.end().await;
}

#[tokio::test]
async fn calls_beside_a_nested_part() {
    let server = server().await;
    let db = &server.db;
    let told = Arc::new(std::sync::Mutex::new(Vec::new()));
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
async fn a_cancelled_read_ends_its_transaction() {
    let server = server().await;
    let db = &server.single();
    insert!(Note { id: 1, body: "a" }).run(db).await.unwrap();
    let endless = "SELECT COUNT(*) FROM all_objects, all_objects, all_objects";
    let later = db.read(async |tx| {
        let waiting = sql(endless).one::<i64>(&tx);
        assert!(tokio::time::timeout(Duration::from_millis(200), waiting).await.is_err());
        notes().count(&tx).await
    });
    assert!(later.await.unwrap_err().to_string().contains("cancelled"));
    assert_eq!(notes().count(db).await.unwrap(), 1);
    // Reading is all it can do.
    let write = db.read(async |tx| sql("DELETE FROM notes").to_vec::<i64>(&tx).await).await;
    assert!(write.unwrap_err().to_string().contains("can only run a `SELECT`"));
    assert_eq!(notes().count(db).await.unwrap(), 1);
    db.clone().close().await.unwrap();
    server.end().await;
}

/// A procedure can save a part of its work before it fails.
#[tokio::test]
async fn procedures_run_once() {
    let server = server().await;
    let db = &server.single();
    let procedure = "CREATE PROCEDURE work(fails NUMBER) AS BEGIN
        INSERT INTO notes (id, body) SELECT COUNT(*), 'x' FROM notes;
        COMMIT;
        IF fails = 1 THEN EXECUTE IMMEDIATE 'SELECT * FROM nowhere'; END IF;
    END;";
    sql(procedure).execute(db).await.unwrap();
    sql("CALL work(:1)").bind(false).execute(db).await.unwrap();
    sql("BEGIN work(:1); END;").bind(true).execute(db).await.unwrap_err();
    assert_eq!(notes().count(db).await.unwrap(), 2);
    // Without a transaction around it, what it changed is saved at its end.
    let change = "BEGIN UPDATE notes SET body = :body WHERE id = :id AND body <> :body; END;";
    sql(change).bind("y").bind(0).execute(db).await.unwrap();
    assert_eq!(notes().filter(|n| n.body.eq("y")).count(&server.db).await.unwrap(), 1);
    let broken = sql("CREATE PROCEDURE broken AS BEGIN nothing; END;").execute(db).await;
    assert!(broken.unwrap_err().to_string().contains("user_errors"));
    db.clone().close().await.unwrap();
    server.end().await;
}

/// Without tokio's timers and with the runtime ending, nothing half done comes back or stays.
#[test]
fn a_runtime_that_ends() {
    let timers = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let server = timers.block_on(server());
    let db = server.single();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let tx = db.begin().await.unwrap();
        insert!(Note { id: 1, body: "undone" }).run(&tx).await.unwrap();
        drop(tx);
    });
    drop(runtime);
    timers.block_on(async {
        insert!(Note { id: 2, body: "saved" }).run(&db).await.unwrap();
        assert_eq!(notes().select(|n| n.id).to_vec(&server.db).await.unwrap(), [2]);
        // Dropped where nobody can clean it.
        let tx = db.begin().await.unwrap();
        insert!(Note { id: 3, body: "undone" }).run(&tx).await.unwrap();
        std::thread::spawn(move || drop(tx)).join().unwrap();
        insert!(Note { id: 3, body: "saved" }).run(&db).await.unwrap();
        db.close().await.unwrap();
        server.end().await;
    });
}

/// Only `db.write` and who called `db.begin` decide when a transaction is saved.
#[tokio::test]
async fn closures_cannot_commit() {
    let server = server().await;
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
    // The driver's own connection saves only what it is told to.
    let client = db.client().await.unwrap();
    client.execute("DELETE FROM notes", &[]).await.unwrap();
    drop(client);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(notes().count(db).await.unwrap(), 1);
    server.end().await;
}

/// A transaction whose connection breaks isn't saved, and nobody is told that it was.
#[tokio::test]
async fn broken_connections() {
    let server = server().await;
    let db = &server.single();
    let admin = server.admin();
    let end = async |session: i64| {
        let serial = sql("SELECT serial# FROM v$session WHERE sid = :1").bind(session);
        let serial: i64 = serial.one(&admin).await.unwrap();
        let text = format!("ALTER SYSTEM KILL SESSION '{session},{serial}' IMMEDIATE");
        sql(text).execute(&admin).await.unwrap();
    };
    let tx = db.begin().await.unwrap();
    insert!(Note { id: 1, body: "a" }).run(&tx).await.unwrap();
    let id = sql("SELECT TO_NUMBER(SYS_CONTEXT('USERENV', 'SID')) FROM dual").one(&tx).await;
    end(id.unwrap()).await;
    let error = tx.commit().await.unwrap_err();
    assert!(matches!(error, Error::Database(_)), "{error:?}");
    // The next call gets a connection that works.
    assert_eq!(notes().count(db).await.unwrap(), 0);
    let idle = session(db).await;
    end(idle).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(notes().count(db).await.unwrap(), 0);
    admin.close().await.unwrap();
    db.clone().close().await.unwrap();
    server.end().await;
}

/// `db.read` right after a table was made, which `READ ONLY` alone can't.
#[tokio::test]
async fn reading_a_new_table() {
    let server = server().await;
    let db = &server.db;
    insert!(Note { id: 0, body: "a" }).run(db).await.unwrap();
    sql("ALTER TABLE notes ADD (more NUMBER)").execute(db).await.unwrap();
    let counts = db.read(async |tx| {
        let first = notes().count(&tx).await?;
        insert!(Note { id: 1, body: "a" }).run(db).await?;
        Ok((first, notes().count(&tx).await?))
    });
    assert_eq!(counts.await.unwrap(), (1, 1));
    // One that is made while the first is old enough to be seen.
    for table in ["older", "newer"] {
        sql(format!("CREATE TABLE {table} (id NUMBER)")).execute(db).await.unwrap();
        sql(format!("INSERT INTO {table} VALUES (1)")).execute(db).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1200)).await;
    }
    let both = db.read(async |tx| {
        let older: i64 = sql("SELECT id FROM older").one(&tx).await?;
        let newer: i64 = sql("SELECT id FROM newer").one(&tx).await?;
        Ok(older + newer)
    });
    assert_eq!(both.await.unwrap(), 2);
    server.end().await;
}

#[tokio::test]
async fn large_batches() {
    let server = server().await;
    let db = &server.db;
    let long = "é".repeat(20_000);
    let rows: Vec<_> = (0..3000)
        .map(|id| Note {
            id,
            body: format!("n{id}"),
            tag: (id % 2 == 0).then(|| id.to_string()),
            ratio: Some(id as f64 / 3.0),
            text: (id % 100 == 0).then(|| long.clone()),
        })
        .collect();
    assert_eq!(notes().insert(db, &rows).await.unwrap(), 3000);
    let back = notes().order_by(|n| n.id).to_vec(db).await.unwrap();
    assert!(back == rows);
    let mut seen = 0;
    let each = notes().order_by(|n| n.id).each(db, |note| {
        assert_eq!(note.id, seen);
        seen += 1;
        Ok(())
    });
    each.await.unwrap();
    assert_eq!(seen, 3000);
    server.end().await;
}

/// Whenever a call is given up, the next user of its connection gets the right answers, and
/// what it wrote is there completely or not at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[queries]
async fn cancelled_at_any_moment() {
    let server = server().await;
    let db = Db::connect(&format!("{}?pool_max=3", server.url)).unwrap();
    let tasks = (0..6_i64).map(|task| {
        let db = db.clone();
        tokio::spawn(async move {
            let (mut given_up, mut saved) = (0, Vec::new());
            // About half of the calls are given up, however fast the server is.
            let mut limit = 25_000;
            for round in 0..120_i64 {
                let key = task * 1000 + round;
                let soon = Duration::from_micros(limit * (key * 7919 % 2000) as u64 / 1000);
                let call = async {
                    let rows = "SELECT :1, LEVEL FROM dual CONNECT BY LEVEL <= 300";
                    let rows: Vec<(i64, i64)> = sql(rows).bind(key).to_vec(&db).await?;
                    assert!(rows.len() == 300 && rows.iter().all(|row| row.0 == key), "{key}");
                    let list = [key * 10, key * 10 + 1, key * 10 + 2];
                    insert!(Note { id, body: "x" } for id in list).run(&db).await
                };
                match tokio::time::timeout(soon, call).await {
                    Ok(written) => {
                        assert_eq!(written.unwrap(), 3);
                        saved.push(key);
                        limit = limit * 9 / 10;
                    }
                    Err(_) => {
                        given_up += 1;
                        limit = limit * 11 / 10 + 10;
                    }
                }
            }
            (given_up, saved)
        })
    });
    let (mut given_up, mut saved) = (0, Vec::new());
    for task in tasks.collect::<Vec<_>>() {
        let (more, keys) = task.await.unwrap();
        given_up += more;
        saved.extend(keys);
    }
    assert!(given_up > 50 && saved.len() > 50, "{given_up} {}", saved.len());
    // Nothing is still on its way once every connection is back.
    db.close().await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    let there = notes().order_by(|n| n.id).select(|n| n.id).to_vec(&server.db).await.unwrap();
    for key in &saved {
        assert!(there.binary_search(&(key * 10)).is_ok(), "{key} was saved");
    }
    for part in there.chunk_by(|a, b| a / 10 == b / 10) {
        assert_eq!(part.len(), 3, "{part:?}");
    }
    server.end().await;
}
