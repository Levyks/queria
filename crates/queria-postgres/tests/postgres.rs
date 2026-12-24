//! What every adapter does, on a real server. See `common` for how to run them.

mod common;

use common::Server;
use jiff::civil::{DateTime, date};
use queria_postgres::prelude::*;
use queria_postgres::{Error, ErrorKind, Migration};

const MIGRATIONS: &[Migration] = queria_postgres::migrations!["migrations/V1__schema.sql"];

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
#[sql(type = "change_state", rename_all = "snake_case")]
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

async fn server(name: &str) -> Server {
    let server = Server::new(name).await;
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
    let server = server("reads").await;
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

    // Postgres must see that both expressions are the same one.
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
    assert!(sorted().filter(|m| m.id.is_in([""; 0])).to_vec(db).await.unwrap().is_empty());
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
        sql("SELECT 'a', $1::int, 1.5::real").bind(-7).one(db).await.unwrap();
    assert_eq!(row, ("a".to_owned(), -7, 1.5));
    let zone: String = sql("SHOW timezone").one(db).await.unwrap();
    assert_eq!(zone, "UTC");
    server.end().await;
}

#[tokio::test]
#[queries]
async fn functions() {
    let server = server("functions").await;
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
    let server = server("writes").await;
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
    let both = meters().filter(|m| m.id != "").update_one(db, |m| [m.model.set("Q")]).await;
    assert!(matches!(both, Err(Error::TooManyRows)));
    assert_eq!(meters().filter(|m| m.model == "Q").count(db).await.unwrap(), 0);
    let by_link = meters().filter(|m| m.r#box().street == "Oak");
    assert_eq!(by_link.update(db, |m| [m.phases.set(m.phases + 4)]).await.unwrap(), 1);
    let unfiltered = meters().delete(db).await;
    assert!(matches!(unfiltered, Err(Error::Unfiltered)));

    let again = insert!(Meter { id: "m1", model: "Q" });
    let error = again.clone().run(db).await.unwrap_err();
    assert!(error.is_unique_violation() && error.violates("meters_pkey"), "{error:?}");
    assert!(error.to_string().contains("Key (id)=(m1) already exists"), "{error}");
    assert_eq!(again.or_ignore().run(db).await.unwrap(), 0);
    let orphan = insert!(Change { meter_id: "no", state: State::Failed, at: at(1) });
    let error = orphan.run(db).await.unwrap_err();
    assert!(matches!(error.kind(), Some(ErrorKind::ForeignKey(_))), "{error:?}");
    assert!(error.violates("changes_meter"), "{error:?}");
    let error = one("m1").update(db, |m| [m.phases.set(5_000_000_000)]).await.unwrap_err();
    assert!(error.to_string().contains("doesn't fit the type int4"), "{error}");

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
    upsert!(Setting { name: t.0, body: "", created: t.1, updated: t.1 } keep created for t in twice)
        .run(db)
        .await
        .unwrap();
    let row = settings().filter(|s| s.name == "t").one(db).await.unwrap();
    assert_eq!((row.created, row.updated), (1, 2));
    assert_eq!(settings().filter(|s| s.name != "s").delete(db).await.unwrap(), 2);

    let many =
        insert!(Setting { name: i.to_string(), body: "", created: i, updated: 0 } for i in 0..1200);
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
    let server = server("transactions").await;
    let db = server.db.clone();
    let add = |name: &'static str| insert!(Setting { name, body: "", created: 0, updated: 0 });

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
    let expected = [("a".to_owned(), String::new()), ("c".to_owned(), String::new())];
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

/// Postgres answers `COMMIT` with success after undoing a transaction in which something
/// failed. That must not look as if it was saved.
#[tokio::test]
#[queries]
async fn a_failed_statement_is_never_forgotten() {
    let server = server("spoiled").await;
    let db = server.db.clone();
    let add = |name: &'static str| insert!(Setting { name, body: "", created: 0, updated: 0 });
    add("a").run(&db).await.unwrap();

    let saved = db
        .write(async |tx| {
            add("b").run(&tx).await?;
            let _ = add("a").run(&tx).await;
            Ok(())
        })
        .await;
    assert!(saved.unwrap_err().to_string().contains("`tx.nested(...)`"));
    let later = db
        .write(async |tx| {
            let _ = add("a").run(&tx).await;
            settings().count(&tx).await
        })
        .await;
    assert!(later.unwrap_err().to_string().contains("an earlier statement"));
    let nested = db
        .write(async |tx| {
            add("c").run(&tx).await?;
            let hidden = tx
                .nested(async |tx| {
                    let _ = add("a").run(&tx).await;
                    Ok::<_, Error>(())
                })
                .await;
            assert!(hidden.is_err());
            add("d").run(&tx).await
        })
        .await;
    assert_eq!(nested.unwrap(), 1);
    let names = settings().order_by(|s| s.name).select(|s| s.name).to_vec(&db).await.unwrap();
    assert_eq!(names, ["a", "c", "d"]);
    server.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[queries]
async fn concurrent_writers() {
    let server = server("concurrent").await;
    for db in [server.db.clone(), server.db.clone().serializable()] {
        settings().everything().delete(&db).await.unwrap();
        insert!(Setting { name: "n", body: "", created: 0, updated: 0 }).run(&db).await.unwrap();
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

/// The next user of a connection gets nothing of the one before, not even from work that
/// was cancelled.
#[tokio::test]
#[queries]
async fn connections_come_back_clean() {
    let server = server("clean").await;
    let db = Db::connect(&format!("{}?pool_max=1", server.url)).unwrap();
    let id = async || sql("SELECT pg_backend_pid()").one::<i64>(&db).await.unwrap();
    let before = id().await;

    sql("SET search_path = nowhere").execute(&db).await.unwrap();
    let path: String = sql("SHOW search_path").one(&db).await.unwrap();
    assert_ne!(path, "nowhere");
    let client = db.client().await.unwrap();
    client
        .batch_execute("BEGIN; SET statement_timeout = 77; CREATE TEMP TABLE t ()")
        .await
        .unwrap();
    drop(client);
    let limit: String = sql("SHOW statement_timeout").one(&db).await.unwrap();
    assert_eq!(limit, "0");
    let zone: String = sql("SHOW timezone").one(&db).await.unwrap();
    assert_eq!(zone, "UTC");

    let add = |name: &'static str| insert!(Setting { name, body: "", created: 0, updated: 0 });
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
    // A result that isn't read to its end.
    let first: i64 = sql("SELECT generate_series(1, 2)").first(&db).await.unwrap().unwrap();
    assert_eq!(first, 1);
    let several = sql("SELECT generate_series(1, 2)").one::<i64>(&db).await;
    assert!(matches!(several, Err(Error::TooManyRows)));
    assert_eq!(settings().count(&db).await.unwrap(), 1);

    // The server stops working on what nobody waits for.
    let before = if id().await == before { before } else { id().await };
    let slow = sql("SELECT pg_sleep(60)::text").one::<String>(&db);
    assert!(tokio::time::timeout(soon, slow).await.is_err());
    let start = std::time::Instant::now();
    let running = "SELECT count(*) FROM pg_stat_activity WHERE pid = $1 AND state = 'active'";
    while sql(running).bind(before).one::<i64>(&db).await.unwrap() > 0 {
        assert!(start.elapsed().as_secs() < 20, "the server is still working");
        tokio::time::sleep(soon).await;
    }
    db.close().await.unwrap();
    server.end().await;
}

/// Prepared statements stay usable when someone changes a table meanwhile.
#[tokio::test]
#[queries]
async fn tables_change_under_prepared_statements() {
    let server = server("stale").await;
    let db = &server.db;
    fill(db).await;
    let model = || meters().filter(|m| m.id == "m1").select(|m| m.model);
    assert_eq!(model().one(db).await.unwrap(), "X");
    let other = Db::connect(&server.url).unwrap();
    let alter = async |ty: &str| {
        let text = format!("ALTER TABLE meters ALTER model TYPE {ty}");
        sql(text).execute(&other).await.unwrap();
    };
    alter("varchar(30)").await;
    assert_eq!(model().one(db).await.unwrap(), "X");
    alter("text").await;
    let both = db.write(async |tx| {
        settings().count(&tx).await?;
        model().one(&tx).await
    });
    assert_eq!(both.await.unwrap(), "X");
    alter("varchar(30)").await;
    assert_eq!(db.write(async |tx| model().one(&tx).await).await.unwrap(), "X");
    sql("DEALLOCATE ALL").one::<String>(db).await.unwrap_err();
    assert_eq!(model().one(db).await.unwrap(), "X");
    other.close().await.unwrap();
    server.end().await;
}

#[tokio::test]
async fn schema() {
    let server = server("schema").await;
    let tables = [BoxRow::TABLE, Meter::TABLE, Change::TABLE, Setting::TABLE];
    server.db.check_schema(&tables).await.unwrap();
    server.end().await;
}
