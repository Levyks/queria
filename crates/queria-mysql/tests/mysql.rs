//! Runs on a TrixDB in this process that speaks MySQL's protocol. With `QUERIA_MYSQL_URL`,
//! such as `mysql://root:secret@127.0.0.1:3306`, on that server instead, where each test
//! makes a database of its own and drops it.

use jiff::civil::{DateTime, date};
use queria_mysql::prelude::*;
use queria_mysql::{Error, ErrorKind, Migration};

const MIGRATIONS: &[Migration] =
    queria_mysql::migrations!["../../queria-trixdb/tests/migrations/V1__schema.sql"];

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

struct Server {
    db: Db,
    url: String,
    /// The database to drop.
    made: Option<String>,
    _trixdb: Option<trixdb::MysqlHandle>,
}

async fn server(name: &str) -> Server {
    let server = match std::env::var("QUERIA_MYSQL_URL") {
        Ok(url) => {
            let made = format!("queria_test_{}_{name}", std::process::id());
            let root = Db::connect(&url).unwrap();
            sql(format!("CREATE DATABASE {made}")).execute(&root).await.unwrap();
            root.close().await.unwrap();
            let url = format!("{}/{made}", url.trim_end_matches('/'));
            let db = Db::connect(&url).unwrap();
            Server { db, url, made: Some(made), _trixdb: None }
        }
        Err(_) => {
            let options = trixdb::MysqlOptions::development_loopback("test").unwrap();
            let handle = trixdb::Database::in_memory()
                .unwrap()
                .serve_mysql_with_options("127.0.0.1:0", options)
                .await
                .unwrap();
            let port = handle.local_addr().port();
            let url = format!("mysql://dev:test@127.0.0.1:{port}");
            let db = Db::connect(&url).unwrap();
            Server { db, url, made: None, _trixdb: Some(handle) }
        }
    };
    assert_eq!(server.db.migrate(MIGRATIONS).await.unwrap(), 1);
    assert_eq!(server.db.migrate(MIGRATIONS).await.unwrap(), 0);
    server
}

impl Server {
    async fn end(self) {
        if let Some(made) = &self.made {
            sql(format!("DROP DATABASE {made}")).execute(&self.db).await.unwrap();
        }
        self.db.close().await.unwrap();
    }
}

fn at(day: i8) -> DateTime {
    date(2026, 3, day).at(10, 30, 15, 250_000_000)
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

    // What sorts by NULL first has to be in a distinct result, and a second time says nothing.
    let boxes = meters().order_by(|m| (m.box_id.asc().nulls_last(), m.box_id.desc()));
    let boxes = boxes.select(|m| m.box_id).distinct().to_vec(db).await.unwrap();
    assert_eq!(boxes, [Some("b1".to_owned()), None]);

    let rows = meters()
        .filter(|m| m.active && (m.phases == 3 || m.model == "Z"))
        .select(|m| (m.id, m.r#box().street, m.changes().count(), m.changes().max(|c| c.attempts)))
        .to_vec(db)
        .await
        .unwrap();
    assert_eq!(rows, [("m1".to_owned(), Some("Oak".to_owned()), 2, Some(3))]);

    let groups = changes()
        .group_by(|c| c.meter_id)
        .having(|g| g.count() > 1)
        .select(|g| (g.key, g.count_where(|c| c.state == State::Failed), g.sum(|c| c.attempts)))
        .to_vec(db)
        .await
        .unwrap();
    assert_eq!(groups, [("m1".to_owned(), 1, 4)]);

    let nested = meters().order_by(|m| m.id).with_many(|m| m.changes().select(|c| c.seq));
    let nested = nested.to_vec(db).await.unwrap();
    assert_eq!(nested.iter().map(|(_, c)| c.len()).collect::<Vec<_>>(), [2, 1]);

    let dates = changes()
        .filter(|c| c.seq == first.seq)
        .select(|c| {
            (c.at.start_of_day(), c.at.start_of_month(), c.at.add_months(1), c.at.add_seconds(-15))
        })
        .one(db)
        .await
        .unwrap();
    assert_eq!(dates.0, date(2026, 3, 5).at(0, 0, 0, 0));
    assert_eq!(dates.1, date(2026, 3, 1).at(0, 0, 0, 0));
    assert_eq!(dates.2, date(2026, 4, 5).at(10, 30, 15, 250_000_000));
    assert_eq!(dates.3, date(2026, 3, 5).at(10, 30, 0, 250_000_000));

    let row: (String, i64, f64) = sql("SELECT 'a', ?, 1.5e0").bind(-7).one(db).await.unwrap();
    assert_eq!(row, ("a".to_owned(), -7, 1.5));
    let sizes: Vec<i64> = meters().select(|m| m.id.char_count()).to_vec(db).await.unwrap();
    assert_eq!(sizes, [2, 2]);
    assert!(meters().filter(|m| m.id.contains("2")).exists(db).await.unwrap());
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

    let again = insert!(Meter { id: "m1", model: "Q" });
    let error = again.clone().run(db).await.unwrap_err();
    assert!(error.is_unique_violation() && error.violates("PRIMARY"), "{error:?}");
    assert_eq!(again.or_ignore().run(db).await.unwrap(), 0);
    let orphan = insert!(Change { meter_id: "no", state: State::Failed, at: at(1) });
    let error = orphan.run(db).await.unwrap_err();
    assert!(matches!(error.kind(), Some(ErrorKind::ForeignKey(_))), "{error:?}");
    assert!(error.violates("changes_meter"), "{error:?}");

    for now in [10, 20] {
        let body = now.to_string();
        upsert!(Setting { name: "s", body, created: now, updated: now } keep created)
            .run(db)
            .await
            .unwrap();
    }
    let row = settings().one(db).await.unwrap();
    assert_eq!((row.body.as_str(), row.created, row.updated), ("20", 10, 20));

    let many =
        insert!(Setting { name: i.to_string(), body: "", created: i, updated: 0 } for i in 0..1200);
    assert_eq!(many.run(db).await.unwrap(), 1200);
    let few = settings().order_by(|s| s.created).take(5);
    assert_eq!(few.delete(db).await.unwrap(), 5);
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
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(told.load(std::sync::atomic::Ordering::Relaxed), 1);
    let names = settings().order_by(|s| s.name).select(|s| s.name).to_vec(&db).await.unwrap();
    assert_eq!(names, ["a", "c"]);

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

#[tokio::test]
async fn schema() {
    let server = server("schema").await;
    let tables = [BoxRow::TABLE, Meter::TABLE, Change::TABLE, Setting::TABLE];
    server.db.check_schema(&tables).await.unwrap();
    server.end().await;
}

/// Reads see one moment whatever the server's usual isolation level is.
#[tokio::test]
async fn snapshots_at_any_level() {
    let server = server("levels").await;
    let add = |name: &'static str| insert!(Setting { name, body: "", created: 0, updated: 0 });
    // TrixDB ignores the snapshot at the other levels too, but without MySQL's warning.
    let real = server.made.is_some();
    let levels = ["REPEATABLE READ", "READ COMMITTED", "SERIALIZABLE"];
    for level in levels.into_iter().take(if real { 3 } else { 1 }) {
        settings().everything().delete(&server.db).await.unwrap();
        let options = mysql_async::Opts::from_url(&server.url).unwrap();
        let setup = vec![format!("SET SESSION TRANSACTION ISOLATION LEVEL {level}")];
        let options = mysql_async::OptsBuilder::from_opts(options).setup(setup);
        let db = Db::new(mysql_async::Pool::new(options));
        let counts = db.read(async |tx| {
            let before = settings().count(&tx).await?;
            add("a").run(&server.db).await?;
            Ok((before, settings().count(&tx).await?))
        });
        assert_eq!(counts.await.unwrap(), (0, 0), "{level}");
        db.close().await.unwrap();
    }
    server.end().await;
}

/// The next user of a connection gets nothing of the one before, not even from work that
/// was cancelled.
#[tokio::test]
#[queries]
async fn connections_come_back_clean() {
    let server = server("clean").await;
    let url = server.url.clone();
    let db = Db::connect(&format!("{url}?pool_min=1&pool_max=1")).unwrap();
    let id = async || sql("SELECT CONNECTION_ID()").one::<u64>(&db).await.unwrap();
    let before = id().await;

    sql("SET SESSION sql_mode = ''").execute(&db).await.unwrap();
    let mode: String = sql("SELECT @@SESSION.sql_mode").one(&db).await.unwrap();
    assert_ne!(mode, "");

    let add = |name: &'static str| insert!(Setting { name, body: "", created: 0, updated: 0 });
    let cancelled = db.write(async |tx| {
        add("a").run(&tx).await?;
        std::future::pending::<()>().await;
        Ok(())
    });
    let limit = std::time::Duration::from_millis(300);
    assert!(tokio::time::timeout(limit, cancelled).await.is_err());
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
    assert_eq!(id().await, before);
    db.close().await.unwrap();
    server.end().await;
}
