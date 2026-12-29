//! What every adapter does, on a real server. See `common` for how to run them.

mod common;

use common::Server;
use jiff::civil::{DateTime, date};
use queria_oracle::prelude::*;
use queria_oracle::{Error, ErrorKind, Migration};

const MIGRATIONS: &[Migration] = queria_oracle::migrations!["migrations/V1__schema.sql"];

#[table("boxes")]
#[derive(Clone, Debug, PartialEq)]
struct BoxRow {
    #[key]
    id: String,
    street: String,
}

#[table("meters")]
#[derive(Clone, Debug, PartialEq)]
struct Meter {
    #[key]
    id: String,
    asset_no: Option<String>,
    model: String,
    #[belongs_to(BoxRow)]
    box_id: Option<String>,
    #[default]
    phases: i64,
    #[default]
    active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, SqlEnum)]
#[sql(rename_all = "snake_case")]
enum State {
    Pending,
    Failed,
}

#[table("changes")]
#[derive(Clone, Debug, PartialEq)]
struct Change {
    #[key]
    #[generated]
    seq: i64,
    #[belongs_to(Meter)]
    meter_id: String,
    state: State,
    #[default]
    attempts: i64,
    delivery: Option<String>,
    #[default]
    is_async: bool,
    at: DateTime,
}

#[table("settings")]
#[derive(Clone, Debug, PartialEq)]
struct Setting {
    #[key]
    name: String,
    body: String,
    created: i64,
    updated: i64,
}

async fn server() -> Server {
    let server = Server::new().await;
    assert_eq!(server.db.migrate(MIGRATIONS).await.unwrap(), 1);
    assert_eq!(server.db.migrate(MIGRATIONS).await.unwrap(), 0);
    server
}

fn at(day: i8) -> DateTime {
    date(2026, 3, day).at(10, 30, 15, 750_000_000)
}

async fn fill(db: &Db) {
    insert!(BoxRow { id: "b1", street: "Oak" }).run(db).await.unwrap();
    let list = [("m1", Some("b1"), 3), ("m2", None, 1)];
    insert!(Meter { id: m.0, model: "X", box_id: m.1.map(str::to_owned), phases: m.2 } for m in list)
        .run(db)
        .await
        .unwrap();
    let rows = [("m1", State::Failed, 3), ("m2", State::Failed, 0), ("m1", State::Pending, 1)];
    let made =
        insert!(Change { meter_id: r.0, state: r.1, attempts: r.2, at: at(5) } for r in rows);
    assert_eq!(made.run(db).await.unwrap(), 3);
}

#[tokio::test]
#[queries]
async fn reads() {
    let server = server().await;
    let db = &server.db;
    fill(db).await;
    let first = changes().order_by(|c| c.seq).first(db).await.unwrap().unwrap();
    assert_eq!((first.at, first.is_async, first.delivery), (at(5), false, None));
    assert_eq!(first.state, State::Failed);

    let rows = meters()
        .filter(|m| m.active && (m.phases == 3 || m.model == "Z"))
        .select(|m| (m.id, m.r#box().street, m.changes().count(), m.changes().max(|c| c.attempts)))
        .to_vec(db)
        .await
        .unwrap();
    assert_eq!(rows, [("m1".to_owned(), Some("Oak".to_owned()), 2, Some(3))]);

    let groups = changes()
        .group_by(|c| c.meter_id)
        .having(|g| g.count() > 1 && g.sum(|c| c.attempts) > 3)
        .select(|g| (g.key, g.count_where(|c| c.state == State::Failed), g.sum(|c| c.attempts)))
        .to_vec(db)
        .await
        .unwrap();
    assert_eq!(groups, [("m1".to_owned(), 1, 4)]);

    // Oracle must see that both expressions are the same one.
    let busy = |c: Changes| c.attempts.is_in([1, 3]).nullable().coalesce(false);
    let groups =
        changes().group_by(busy).order_by(|g| g.key).select(|g| (g.key.clone(), g.count()));
    assert_eq!(groups.to_vec(db).await.unwrap(), [(false, 1), (true, 2)]);

    let nested = meters().order_by(|m| m.id).with_many(|m| m.changes().select(|c| c.seq));
    let nested = nested.to_vec(db).await.unwrap();
    assert_eq!(nested.iter().map(|(_, c)| c.len()).collect::<Vec<_>>(), [2, 1]);

    // Every way a list can be used.
    let ids = |found: Vec<Meter>| found.into_iter().map(|m| m.id).collect::<Vec<_>>();
    let sorted = || meters().order_by(|m| m.id);
    let three = ["m1", "m2", "m3"];
    assert_eq!(ids(sorted().filter(|m| m.id.is_in(three)).to_vec(db).await.unwrap()), ["m1", "m2"]);
    assert_eq!(ids(sorted().filter(|m| !m.id.is_in(["m1"])).to_vec(db).await.unwrap()), ["m2"]);
    assert!(sorted().filter(|m| m.id.is_in(["x"; 0])).to_vec(db).await.unwrap().is_empty());
    assert_eq!(sorted().filter(|m| m.phases.is_in([m.phases])).count(db).await.unwrap(), 2);
    let failed = changes().filter(|c| c.state.is_in([State::Failed]));
    assert_eq!(failed.clone().count(db).await.unwrap(), 2);
    let of_failed = || changes().filter(|c| c.state == State::Failed).select(|c| c.meter_id);
    assert_eq!(meters().filter(|m| m.id.is_in(of_failed())).count(db).await.unwrap(), 2);

    // A parameter whose type nothing around it tells.
    let state = changes()
        .order_by(|c| c.seq)
        .select(|c| case(c.attempts > 2, State::Failed).otherwise(State::Pending))
        .to_vec(db)
        .await
        .unwrap();
    assert_eq!(state, [State::Failed, State::Pending, State::Pending]);
    assert_eq!(meters().select(|_| value("x")).first(db).await.unwrap().unwrap(), "x");

    let row: (String, i64, f64) =
        sql("SELECT 'a', :1, 1.5 FROM dual").bind(-7).one(db).await.unwrap();
    assert_eq!(row, ("a".to_owned(), -7, 1.5));
    let zone: String = sql("SELECT SESSIONTIMEZONE FROM dual").one(db).await.unwrap();
    assert_eq!(zone, "+00:00");
    server.end().await;
}

#[tokio::test]
#[queries]
async fn functions() {
    let server = server().await;
    let db = &server.db;
    fill(db).await;
    sql("UPDATE boxes SET street = '  Oak_Street 1% '").execute(db).await.unwrap();
    macro_rules! street {
        ($f:expr) => {
            boxes().select($f).one(db).await.unwrap()
        };
    }
    assert_eq!(street!(|b| b.street.trim().to_uppercase()), "OAK_STREET 1%");
    assert_eq!(street!(|b| (b.street.trim_start(), b.street.trim_end())).0, "Oak_Street 1% ");
    assert_eq!(street!(|b| b.street.char_count()), 16);
    assert_eq!(street!(|b| b.street.substring(2, 3)), "Oak");
    assert_eq!(street!(|b| b.street.substring(6, u32::MAX)), "Street 1% ");
    assert_eq!(street!(|b| b.street.substring(u32::MAX, 1)), "");
    assert_eq!(street!(|b| b.street.replace(" ", "").concat("!")), "Oak_Street1%!");
    assert_eq!(street!(|b| b.id.replace("b", "4").to_integer()), 41);
    let found = street!(|b| (
        b.street.contains("k_S"),
        b.street.contains("k-S"),
        b.street.contains("1%"),
        b.street.contains("oak"),
        b.street.contains(b.id.substring(1, 1)),
        b.street.starts_with("  O"),
        b.street.starts_with(b.id),
    ));
    assert_eq!(found, (true, false, true, false, true, true, false));
    let found = street!(|b| (
        b.street.ends_with("% "),
        b.street.ends_with(b.street),
        b.street.contains_ignore_case("OAK_"),
        b.street.contains_ignore_case(b.street.to_uppercase()),
        b.street.starts_with_ignore_case("  oak"),
        b.id.eq_ignore_case("B1"),
        b.street.matches("^ +O.k"),
    ));
    assert_eq!(found, (true, true, true, true, true, true, true));

    let numbers = changes().filter(|c| c.attempts == 3).select(|c| {
        (
            (-c.attempts).abs(),
            c.attempts.round(2),
            (c.attempts.to_float() * 1.256).round(2),
            (c.attempts.to_float() * 1.5).floor(),
            (c.attempts.to_float() * 1.5).ceil(),
            c.attempts.divide(2),
            c.attempts.divide(0),
            c.attempts.remainder(2),
            c.attempts.remainder(0),
            c.attempts.to_float().remainder(2.0),
            c.attempts.to_text(),
        )
    });
    let numbers = numbers.one(db).await.unwrap();
    assert_eq!(
        numbers,
        (3, 3, 3.77, 4.0, 5.0, Some(1.5), None, Some(1), None, Some(1.0), "3".into())
    );

    let dates = changes().filter(|c| c.attempts == 3).select(|c| {
        (
            (c.at.year(), c.at.month(), c.at.day(), c.at.hour(), c.at.minute(), c.at.second()),
            c.at.start_of_day(),
            c.at.start_of_month(),
            c.at.start_of_year(),
            c.at.add_months(-1).add_days(24).add_months(1),
            c.at.add_seconds(-15),
            c.at.seconds_since(at(4)),
            c.at.seconds_since(date(2026, 3, 5).at(10, 30, 17, 0)),
        )
    });
    let dates = dates.one(db).await.unwrap();
    assert_eq!(dates.0, (2026, 3, 5, 10, 30, 15));
    assert_eq!(dates.1, date(2026, 3, 5).at(0, 0, 0, 0));
    assert_eq!(dates.2, date(2026, 3, 1).at(0, 0, 0, 0));
    assert_eq!(dates.3, date(2026, 1, 1).at(0, 0, 0, 0));
    assert_eq!(dates.4, date(2026, 4, 1).at(10, 30, 15, 750_000_000));
    assert_eq!(dates.5, date(2026, 3, 5).at(10, 30, 0, 750_000_000));
    assert_eq!((dates.6, dates.7), (86_400, -1));

    let totals = changes().totals().select(|t| {
        (
            t.sum(|c| c.attempts),
            t.avg(|c| c.attempts),
            t.min(|c| c.at),
            t.count_distinct(|c| c.state),
        )
    });
    assert_eq!(totals.one(db).await.unwrap(), (Some(4), Some(4.0 / 3.0), Some(at(5)), 2));
    let different = changes().filter(|c| c.delivery.is_distinct_from("x")).count(db).await;
    assert_eq!(different.unwrap(), 3);
    let same = changes().filter(|c| !c.state.is_distinct_from(State::Pending)).count(db).await;
    assert_eq!(same.unwrap(), 1);
    // A comparison with NULL is false in a result, too.
    let unknown = changes().select(|c| c.delivery == "x").first(db).await.unwrap();
    assert_eq!(unknown, Some(false));
    server.end().await;
}

#[tokio::test]
#[queries]
async fn writes() {
    let server = server().await;
    let db = &server.db;
    fill(db).await;
    let id = insert!(Change { meter_id: "m2", state: State::Pending, at: at(9) }).id(db).await;
    let last = changes().max(db, |c| c.seq).await.unwrap();
    assert_eq!(Some(id.unwrap()), last);

    let one = |id: &'static str| meters().filter(move |m| m.id == id);
    assert!(one("m1").update_one(db, |m| [m.model.set("Y")]).await.unwrap());
    // Found, though nothing changes.
    assert!(one("m1").update_one(db, |m| [m.model.set("Y")]).await.unwrap());
    assert!(!one("m9").update_one(db, |m| [m.model.set("Y")]).await.unwrap());
    let both = meters().filter(|m| m.id != "x").update_one(db, |m| [m.model.set("Q")]).await;
    assert!(matches!(both, Err(Error::TooManyRows)));
    assert_eq!(meters().filter(|m| m.model == "Q").count(db).await.unwrap(), 0);
    let by_link = meters().filter(|m| m.r#box().street == "Oak");
    assert_eq!(by_link.update(db, |m| [m.phases.set(m.phases + 4)]).await.unwrap(), 1);
    let unfiltered = meters().delete(db).await;
    assert!(matches!(unfiltered, Err(Error::Unfiltered)));

    let again = insert!(Meter { id: "m1", model: "Q" });
    let error = again.clone().run(db).await.unwrap_err();
    assert!(error.is_unique_violation() && error.violates("meters_pk"), "{error:?}");
    assert!(error.to_string().starts_with("ORA-00001: unique constraint ("), "{error}");
    assert_eq!(again.or_ignore().run(db).await.unwrap(), 0);
    let orphan = insert!(Change { meter_id: "no", state: State::Failed, at: at(1) });
    let error = orphan.run(db).await.unwrap_err();
    assert!(matches!(error.kind(), Some(ErrorKind::ForeignKey(_))), "{error:?}");
    assert!(error.violates("changes_meter"), "{error:?}");
    let error = one("m1").update(db, |m| [m.phases.set(50_000_000_000)]).await.unwrap_err();
    assert!(error.to_string().contains("specified precision"), "{error}");

    for now in [10, 20] {
        let body = now.to_string();
        upsert!(Setting { name: "s", body, created: now, updated: now } keep created)
            .run(db)
            .await
            .unwrap();
    }
    let row = settings().one(db).await.unwrap();
    assert_eq!((row.body.as_str(), row.created, row.updated), ("20", 10, 20));
    // The same key twice in one list: the last one wins, as in a loop.
    let twice = [("t", 1), ("u", 1), ("t", 2)];
    upsert!(Setting { name: t.0, body: "-", created: t.1, updated: t.1 } keep created for t in twice)
        .run(db)
        .await
        .unwrap();
    let row = settings().filter(|s| s.name == "t").one(db).await.unwrap();
    assert_eq!((row.created, row.updated), (1, 2));
    assert_eq!(settings().filter(|s| s.name != "s").delete(db).await.unwrap(), 2);

    let many = insert!(Setting { name: i.to_string(), body: "-", created: i, updated: 0 } for i in 0..1200);
    assert_eq!(many.run(db).await.unwrap(), 1200);
    let few = settings().order_by(|s| s.created).take(5);
    assert_eq!(few.clone().delete(db).await.unwrap(), 5);
    assert_eq!(settings().min(db, |s| s.created).await.unwrap(), Some(5));
    let few = few.skip(1);
    assert_eq!(few.update(db, |s| [s.updated.set(s.created * 2)]).await.unwrap(), 4);
    let changed = settings().filter(|s| s.updated != 0 && s.name != "s").order_by(|s| s.created);
    let changed = changed.select(|s| (s.created, s.updated)).to_vec(db).await.unwrap();
    assert_eq!(changed, [(6, 12), (7, 14), (8, 16), (9, 18)]);
    assert_eq!(settings().filter(|s| s.name != "s").delete(db).await.unwrap(), 1195);
    server.end().await;
}

#[tokio::test]
#[queries]
async fn transactions() {
    let server = server().await;
    let db = server.db.clone();
    let add = |name: &'static str| insert!(Setting { name, body: "-", created: 0, updated: 0 });

    let failed: Result<()> = db
        .write(async |tx| {
            add("a").run(&tx).await?;
            assert_eq!(settings().count(&tx).await?, 1);
            Err(Error::other("no"))
        })
        .await;
    assert_eq!(failed.unwrap_err().to_string(), "no");
    assert_eq!(settings().count(&db).await.unwrap(), 0);

    // Dropping it undoes it.
    let tx = db.begin().await.unwrap();
    add("a").run(&tx).await.unwrap();
    drop(tx);

    let told = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    db.write(async |tx| {
        add("a").run(&tx).await?;
        let told = told.clone();
        tx.after_commit(move || {
            told.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        });
        let inner = tx
            .nested(async |tx| {
                add("b").run(&tx).await?;
                add("a").run(&tx).await
            })
            .await;
        assert!(inner.unwrap_err().is_unique_violation());
        add("c").run(&tx).await?;
        // One that fails halfway undoes only itself.
        let both = settings().everything().update_one(&tx, |s| [s.body.set("x")]).await;
        assert!(matches!(both, Err(Error::TooManyRows)));
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(told.load(std::sync::atomic::Ordering::Relaxed), 1);
    let rows = settings().order_by(|s| s.name).select(|s| (s.name, s.body));
    let expected = [("a".to_owned(), "-".to_owned()), ("c".to_owned(), "-".to_owned())];
    assert_eq!(rows.to_vec(&db).await.unwrap(), expected);

    db.read(async |tx| {
        assert_eq!(settings().count(&tx).await?, 2);
        add("z").run(&db).await?;
        assert_eq!(settings().count(&tx).await?, 2);
        Ok(())
    })
    .await
    .unwrap();
    server.end().await;
}

/// Only the failed statement is undone, so a closure can go on after an error.
#[tokio::test]
#[queries]
async fn a_transaction_goes_on_after_an_error() {
    let server = server().await;
    let db = server.db.clone();
    let add = |name: &'static str| insert!(Setting { name, body: "-", created: 0, updated: 0 });
    add("a").run(&db).await.unwrap();
    db.write(async |tx| {
        add("b").run(&tx).await?;
        assert!(add("a").run(&tx).await.unwrap_err().is_unique_violation());
        // Of a list, everything is undone.
        let list =
            insert!(Setting { name, body: "-", created: 0, updated: 0 } for name in ["x", "a"]);
        assert!(list.run(&tx).await.unwrap_err().is_unique_violation());
        add("c").run(&tx).await
    })
    .await
    .unwrap();
    let list = insert!(Setting { name, body: "-", created: 0, updated: 0 } for name in ["x", "a"]);
    assert!(list.run(&db).await.unwrap_err().is_unique_violation());
    let names = settings().order_by(|s| s.name).select(|s| s.name).to_vec(&db).await.unwrap();
    assert_eq!(names, ["a", "b", "c"]);
    server.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[queries]
async fn concurrent_writers() {
    let server = server().await;
    for db in [server.db.clone(), server.db.clone().serializable()] {
        settings().everything().delete(&db).await.unwrap();
        insert!(Setting { name: "n", body: "-", created: 0, updated: 0 }).run(&db).await.unwrap();
        let locks = !format!("{db:?}").contains("serializable: true");
        let tasks: Vec<_> = (0..4)
            .map(|_| {
                let db = db.clone();
                tokio::spawn(async move {
                    for _ in 0..10 {
                        db.write(async |tx| {
                            let row = settings().select(|s| s.updated);
                            let n = if locks {
                                row.for_update().one(&tx).await?
                            } else {
                                row.one(&tx).await?
                            };
                            settings().everything().update(&tx, |s| [s.updated.set(n + 1)]).await
                        })
                        .await
                        .unwrap();
                    }
                })
            })
            .collect();
        for task in tasks {
            task.await.unwrap();
        }
        assert_eq!(settings().select(|s| s.updated).one(&db).await.unwrap(), 40);
    }
    server.end().await;
}

const SESSION: &str = "SELECT TO_NUMBER(SYS_CONTEXT('USERENV', 'SID')) FROM dual";

/// The next user of a connection gets nothing of the one before, not even from work that
/// was cancelled.
#[tokio::test]
#[queries]
async fn connections_come_back_clean() {
    let server = server().await;
    let db = server.single();
    let one = async |text: &str| sql(text).one::<String>(&db).await.unwrap();

    sql("ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY'").execute(&db).await.unwrap();
    assert_eq!(one("SELECT TO_CHAR(DATE '2026-03-05') FROM dual").await, "2026-03-05 00:00:00");
    let client = db.client().await.unwrap();
    client.execute("ALTER SESSION SET TIME_ZONE = '-03:00'", &[]).await.unwrap();
    client.execute("INSERT INTO settings VALUES ('x', 'x', 0, 0)", &[]).await.unwrap();
    drop(client);
    assert_eq!(one("SELECT SESSIONTIMEZONE FROM dual").await, "+00:00");
    assert_eq!(settings().count(&db).await.unwrap(), 0);

    // What blocks change is undone too, and the connection stays.
    let package = "CREATE PACKAGE memory AS last NUMBER := 1; FUNCTION get RETURN NUMBER; END;";
    let body = "CREATE PACKAGE BODY memory AS
                    FUNCTION get RETURN NUMBER IS BEGIN RETURN last; END; END;";
    let procedure = "CREATE PROCEDURE sly AUTHID CURRENT_USER AS BEGIN
        EXECUTE IMMEDIATE 'ALTER SESSION SET CURRENT_SCHEMA = SYS NLS_DATE_FORMAT = ''DD''';
        END;";
    for text in [package, body, procedure] {
        sql(text).execute(&db).await.unwrap();
    }
    let before: i64 = sql(SESSION).one(&db).await.unwrap();
    sql("BEGIN memory.last := :1; sly; END;").bind(7).execute(&db).await.unwrap();
    let last: i64 = sql("SELECT memory.get FROM dual").one(&db).await.unwrap();
    assert_eq!(last, 1);
    assert_eq!(one("SELECT TO_CHAR(DATE '2026-03-05') FROM dual").await, "2026-03-05 00:00:00");
    assert_eq!(settings().count(&db).await.unwrap(), 0);
    assert_eq!(sql(SESSION).one::<i64>(&db).await.unwrap(), before);

    let add = |name: &'static str| insert!(Setting { name, body: "-", created: 0, updated: 0 });
    let soon = std::time::Duration::from_millis(300);
    let cancelled = db.write(async |tx| {
        add("a").run(&tx).await?;
        std::future::pending::<()>().await;
        Ok(())
    });
    assert!(tokio::time::timeout(soon, cancelled).await.is_err());
    assert_eq!(settings().count(&db).await.unwrap(), 0);

    // Also a transaction kept by hand, and errors.
    let tx = db.begin().await.unwrap();
    add("b").run(&tx).await.unwrap();
    drop(tx);
    assert_eq!(settings().count(&db).await.unwrap(), 0);
    add("c").run(&db).await.unwrap();
    assert!(add("c").run(&db).await.unwrap_err().is_unique_violation());
    let count = db.read(async |tx| settings().count(&tx).await).await.unwrap();
    assert_eq!(count, 1);
    // A row that was locked outside a transaction is free again.
    settings().for_update().to_vec(&db).await.unwrap();
    assert_eq!(settings().count(&db).await.unwrap(), 1);
    let free = sql("SELECT name FROM settings FOR UPDATE NOWAIT");
    free.to_vec::<String>(&server.db).await.unwrap();
    // A result that isn't read to its end.
    let many = "SELECT LEVEL FROM dual CONNECT BY LEVEL <= 5000";
    let first: i64 = sql(many).first(&db).await.unwrap().unwrap();
    assert_eq!(first, 1);
    let several = sql(many).one::<i64>(&db).await;
    assert!(matches!(several, Err(Error::TooManyRows)));
    assert_eq!(settings().count(&db).await.unwrap(), 1);
    assert_eq!(sql(SESSION).one::<i64>(&db).await.unwrap(), before);

    // The server stops working on what nobody waits for, and the connection stays.
    let slow = sql("SELECT COUNT(*) FROM all_objects, all_objects, all_objects").one::<i64>(&db);
    assert!(tokio::time::timeout(soon, slow).await.is_err());
    let start = std::time::Instant::now();
    let running = "SELECT COUNT(*) FROM v$session WHERE sid = :1 AND status = 'ACTIVE'";
    let admin = server.admin();
    while sql(running).bind(before).one::<i64>(&admin).await.unwrap() > 0 {
        assert!(start.elapsed().as_secs() < 20, "the server is still working");
        tokio::time::sleep(soon).await;
    }
    assert_eq!(sql(SESSION).one::<i64>(&db).await.unwrap(), before);
    admin.close().await.unwrap();
    db.close().await.unwrap();
    server.end().await;
}

/// Statements that are ready stay usable when someone changes a table meanwhile.
#[tokio::test]
#[queries]
async fn tables_change_under_prepared_statements() {
    let server = server().await;
    let db = &server.single();
    fill(db).await;
    let model = || meters().filter(|m| m.id == "m1").select(|m| m.model);
    assert_eq!(model().one(db).await.unwrap(), "X");
    let other = &server.db;
    let alter = async |change: &str| {
        sql(format!("ALTER TABLE meters {change}")).execute(other).await.unwrap();
    };
    let all = async |from: &Db| {
        let text = "SELECT * FROM meters ORDER BY id";
        sql(text).to_vec::<(String, Option<String>, String)>(from).await.unwrap().len()
    };
    assert_eq!(all(db).await, 2);
    alter("MODIFY model VARCHAR2(30)").await;
    assert_eq!(model().one(db).await.unwrap(), "X");
    assert_eq!(all(db).await, 2);
    // Now with a LOB, about which the server was told something.
    alter("ADD (notes CLOB)").await;
    for _ in 0..2 {
        assert_eq!(all(db).await, 2);
    }
    alter("ADD (extra DATE)").await;
    assert_eq!(all(db).await, 2);
    alter("ADD (extra_2 DATE)").await;
    let both = db.write(async |tx| {
        settings().count(&tx).await?;
        let text = "SELECT * FROM meters ORDER BY id";
        sql(text).to_vec::<(String, Option<String>, String)>(&tx).await
    });
    assert_eq!(both.await.unwrap().len(), 2);
    alter("DROP (notes)").await;
    assert_eq!(all(db).await, 2);
    assert_eq!(model().one(db).await.unwrap(), "X");
    db.clone().close().await.unwrap();
    server.end().await;
}

#[tokio::test]
async fn schema() {
    let server = server().await;
    let tables = [BoxRow::TABLE, Meter::TABLE, Change::TABLE, Setting::TABLE];
    server.db.check_schema(&tables).await.unwrap();
    server.end().await;
}
