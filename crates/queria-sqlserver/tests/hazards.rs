//! Ways to lose data, to spoil a connection for its next user, or to get wrong rows. See
//! `common` for how to run them.

mod common;

use std::time::Duration;

use common::Server;
use queria_sqlserver::prelude::*;
use queria_sqlserver::{Error, ErrorKind, Migration};

const MIGRATIONS: &[Migration] = &[Migration {
    name: "V1__notes.sql",
    sql: "CREATE TABLE notes (
              id INT PRIMARY KEY, body NVARCHAR(MAX) NOT NULL, tag VARCHAR(40), count INT,
              INDEX notes_tag UNIQUE (tag) WHERE tag IS NOT NULL
          );",
}];

#[table("notes")]
#[derive(Clone, Debug, PartialEq)]
struct Note {
    #[key]
    id: i64,
    body: String,
    tag: Option<String>,
    count: Option<i64>,
}

const SOON: Duration = Duration::from_millis(300);

async fn server(name: &str) -> Server {
    let server = Server::new(name).await;
    server.db.migrate(MIGRATIONS).await.unwrap();
    server
}

/// A pool of one connection, so that every call gets the same.
fn single(server: &Server) -> Db {
    Db::connect(&format!("{}&pool_max=1", server.url)).unwrap()
}

/// Tells one connection from another, also when the number of a closed one is used again.
async fn connection(db: &Db) -> String {
    let text = "SELECT CONVERT(VARCHAR(40), connection_id) FROM sys.dm_exec_connections \
                WHERE session_id = @@SPID";
    sql(text).one(db).await.unwrap()
}

/// With versions, as Azure has it, those who read don't wait for those who write.
async fn with_versions(server: &Server) {
    let versions = "ALTER DATABASE CURRENT SET READ_COMMITTED_SNAPSHOT ON WITH ROLLBACK IMMEDIATE";
    sql(versions).execute(&single(server)).await.unwrap();
    notes().everything().delete(&server.db).await.unwrap();
}

async fn count(db: &Db) -> i64 {
    notes().count(db).await.unwrap()
}

/// The next user of a connection gets nothing of the one before.
#[tokio::test]
async fn connections_come_back_clean() {
    let server = server("clean").await;
    let db = &single(&server);
    let before = connection(db).await;
    let options = "SELECT CONCAT(@@OPTIONS, ' ', @@LOCK_TIMEOUT, ' ', @@DATEFIRST, ' ', \
                   @@TRANCOUNT, ' ', DB_NAME(), ' ', transaction_isolation_level, ' ', \
                   CONVERT(VARCHAR(50), SESSION_CONTEXT(N'who')), ' ', \
                   OBJECT_ID('tempdb..#mine'), ' ', APPLOCK_MODE('public', 'mine', 'Session')) \
                   FROM sys.dm_exec_sessions WHERE session_id = @@SPID";
    let clean: String = sql(options).one(db).await.unwrap();
    assert!(clean.ends_with(" 2   NoLock"), "{clean}");
    for change in [
        "SET LOCK_TIMEOUT 77",
        "SET DATEFIRST 3; SET XACT_ABORT ON; SET NOCOUNT ON; SET ANSI_NULLS OFF",
        "SET IMPLICIT_TRANSACTIONS ON; SELECT * FROM notes",
        "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE",
        "CREATE TABLE #mine (a INT)",
        "USE master",
        "BEGIN TRANSACTION; INSERT INTO notes (id, body) VALUES (99, '')",
        "EXEC sp_set_session_context 'who', 'ann'",
        "EXEC sp_getapplock 'mine', 'Exclusive', 'Session'",
    ] {
        sql(change).execute(db).await.unwrap();
        assert_eq!(sql(options).one::<String>(db).await.unwrap(), clean, "after {change}");
    }
    // The same where it looks like a query.
    let hidden = "SELECT 1; EXEC sp_set_session_context 'who', @P1";
    sql(hidden).bind("ann").to_vec::<i64>(db).await.unwrap();
    assert_eq!(sql(options).one::<String>(db).await.unwrap(), clean);
    let hidden = "SELECT 1; SET CONTEXT_INFO 0x55";
    sql(hidden).to_vec::<i64>(db).await.unwrap();
    let context: Option<Vec<u8>> = sql("SELECT CONTEXT_INFO()").one(db).await.unwrap();
    assert!(context.is_none_or(|bytes| !bytes.starts_with(&[0x55])));
    let begun = sql("SELECT 1 BEGIN TRANSACTION INSERT INTO notes (id, body) VALUES (98, '')");
    assert!(begun.to_vec::<i64>(db).await.is_err());
    assert_eq!(sql(options).one::<String>(db).await.unwrap(), clean);
    assert_eq!(count(db).await, 0);
    assert_eq!(connection(db).await, before, "it was reset, and not replaced");

    // What the driver's client did costs the connection.
    let mut client = db.client().await.unwrap();
    client.simple_query("BEGIN TRANSACTION; SET LOCK_TIMEOUT 5").await.unwrap();
    drop(client);
    assert_eq!(sql(options).one::<String>(db).await.unwrap(), clean);
    db.clone().close().await.unwrap();
    server.end().await;
}

#[tokio::test]
async fn cancelled_calls_leave_nothing() {
    let server = server("cancel").await;
    let db = &single(&server);
    let add = |id: i64| insert!(Note { id, body: "x" });
    let cancelled = db.write(async |tx| {
        add(1).run(&tx).await?;
        std::future::pending::<()>().await;
        Ok(())
    });
    assert!(tokio::time::timeout(SOON, cancelled).await.is_err());
    assert_eq!(count(db).await, 0);
    // By hand, and errors.
    let tx = db.begin().await.unwrap();
    add(2).run(&tx).await.unwrap();
    drop(tx);
    assert_eq!(count(db).await, 0);
    add(3).run(db).await.unwrap();
    assert!(add(3).run(db).await.unwrap_err().is_unique_violation());
    assert_eq!(db.read(async |tx| notes().count(&tx).await).await.unwrap(), 1);

    // In the middle of a statement that writes. The server undoes it, and soon.
    let slow = "UPDATE notes SET body = 'changed'; WAITFOR DELAY '00:01:00'";
    let in_transaction = db.write(async |tx| sql(slow).execute(&tx).await);
    assert!(tokio::time::timeout(SOON, in_transaction).await.is_err());
    let start = std::time::Instant::now();
    assert_eq!(notes().select(|n| n.body).one(db).await.unwrap(), "x");
    assert!(start.elapsed().as_secs() < 5, "the server went on");
    let busy = "SELECT COUNT(*) FROM sys.dm_exec_requests \
                WHERE database_id = DB_ID() AND session_id <> @@SPID";
    while sql(busy).one::<i64>(db).await.unwrap() > 0 {
        assert!(start.elapsed().as_secs() < 5, "the server is still working");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // While rows arrive, at many different places.
    let rows = "SELECT a.object_id, a.name, REPLICATE(CAST(N'x' AS NVARCHAR(MAX)), 9000) \
                FROM sys.all_columns a CROSS JOIN sys.all_columns b";
    for wait in 0..30 {
        let reading = sql(rows).to_vec::<(i64, String, String)>(db);
        assert!(tokio::time::timeout(Duration::from_millis(wait), reading).await.is_err());
        assert_eq!(count(db).await, 1);
    }
    db.clone().close().await.unwrap();
    server.end().await;
}

/// `COMMIT` must not look successful when something of the transaction is missing.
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
        let _ = tokio::time::timeout(SOON, slow.run(&tx)).await;
        Ok(())
    });
    let (saved, ()) = tokio::join!(saved, async {
        tokio::time::sleep(SOON * 2).await;
        other.commit().await.unwrap();
    });
    assert!(saved.unwrap_err().to_string().contains("cancelled"));
    assert!(!told.load(std::sync::atomic::Ordering::Relaxed));
    assert_eq!(count(db).await, 1);

    // A result that fails after the part that was read.
    let saved = db
        .write(async |tx| {
            insert!(Note { id: 2, body: "a" }).run(&tx).await?;
            let rows = sql("SELECT TOP (5000) 1 / (3 - ROW_NUMBER() OVER (ORDER BY object_id)) \
                            FROM sys.all_columns");
            let _: Option<i64> = rows.first(&tx).await?;
            Ok(())
        })
        .await;
    assert!(saved.is_err());
    assert_eq!(count(db).await, 1);
    server.end().await;
}

/// Some errors undo the whole transaction at once. What comes later would be saved alone.
#[tokio::test]
#[queries]
async fn errors_that_end_the_transaction() {
    let server = server("doomed").await;
    let db = &server.db;
    let trigger = "CREATE TRIGGER no_nines ON notes AFTER INSERT AS
        IF EXISTS (SELECT 1 FROM inserted WHERE id = 9) BEGIN
            ROLLBACK TRANSACTION; THROW 50001, 'no nines', 1;
        END";
    sql(trigger).execute(db).await.unwrap();
    let nine = insert!(Note { id: 9, body: "" }).run(db).await.unwrap_err().to_string();
    assert!(nine.contains("no nines (in no_nines)"), "{nine}");
    for bad in [
        "SELECT CAST('x' AS INT)",
        "SELECT CAST('x' AS DATETIME2)",
        "INSERT INTO notes (id, body) VALUES (9, '')",
        "SELECT JSON_VALUE('{', '$.a')",
        "SET XACT_ABORT ON; SELECT 1 / 0",
        "ROLLBACK TRANSACTION; SELECT 1 / 0",
        "COMMIT TRANSACTION",
    ] {
        // Without looking at the error.
        let saved = db
            .write(async |tx| {
                insert!(Note { id: 1, body: "first" }).run(&tx).await?;
                let _ = sql(bad).execute(&tx).await;
                let _ = insert!(Note { id: 2, body: "second" }).run(&tx).await;
                Ok(())
            })
            .await;
        assert!(saved.is_err(), "{bad}");
        assert_eq!(notes().filter(|n| n.id == 2).count(db).await.unwrap(), 0, "{bad}");
        // The error inside a part of it.
        let saved = db
            .write(async |tx| {
                insert!(Note { id: 3, body: "first" }).run(&tx).await?;
                let part = tx.nested(async |tx| sql(bad).execute(&tx).await).await;
                if !bad.starts_with("COMMIT") {
                    assert!(part.is_err(), "{bad}");
                }
                let _ = insert!(Note { id: 4, body: "second" }).run(&tx).await;
                Ok(())
            })
            .await;
        assert!(saved.is_err(), "{bad}");
        assert_eq!(notes().filter(|n| n.id == 4).count(db).await.unwrap(), 0, "{bad}");
        notes().everything().delete(db).await.unwrap();
    }
    // The first error is the reason, and the next one says what became of the transaction.
    let next = db
        .write(async |tx| {
            let part = sql("SELECT CAST('x' AS INT)");
            let part = tx.nested(async |tx| part.one::<i64>(&tx).await).await;
            let reason = part.unwrap_err().to_string();
            assert!(reason.contains("Conversion failed"), "{reason}");
            insert!(Note { id: 5, body: "" }).run(&tx).await
        })
        .await;
    let text = next.unwrap_err().to_string();
    assert!(text.contains("undid the whole transaction"), "{text}");
    assert!(text.contains("Conversion failed"), "{text}");
    server.end().await;
}

/// A savepoint goes to the server with the next statement. If that one can't even begin, an
/// older savepoint must not be taken for it.
#[tokio::test]
async fn savepoints_dont_mix() {
    let server = server("savepoints").await;
    let db = &server.db;
    let add = |id: i64| insert!(Note { id, body: "x" });
    db.write(async |tx| {
        tx.nested(async |tx| add(1).run(&tx).await).await?;
        add(2).run(&tx).await?;
        for wrong in ["SELECT FROM WHERE", "SELECT nothing FROM notes", "SELECT * FROM nowhere"] {
            let part = tx.nested(async |tx| sql(wrong).to_vec::<i64>(&tx).await).await;
            assert!(matches!(part, Err(Error::Database(_))), "{part:?}");
        }
        let part = tx.nested(async |tx| {
            add(3).run(&tx).await?;
            tx.nested(async |tx| add(4).run(&tx).await).await?;
            let inner = tx.nested(async |tx| {
                add(5).run(&tx).await?;
                add(1).run(&tx).await
            });
            assert!(inner.await.unwrap_err().is_unique_violation());
            Ok::<_, Error>(())
        });
        part.await?;
        let undone = tx.nested(async |tx| {
            add(6).run(&tx).await?;
            Err::<(), _>(Error::other("no"))
        });
        assert!(undone.await.is_err());
        // Nothing was sent since the savepoint.
        assert!(tx.nested(async |_| Err::<(), _>(Error::other("no"))).await.is_err());
        add(7).run(&tx).await
    })
    .await
    .unwrap();
    let ids = notes().order_by(|n| n.id).select(|n| n.id).to_vec(db).await.unwrap();
    assert_eq!(ids, [1, 2, 3, 4, 7]);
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
    assert_eq!(count(db).await, 9);
    server.end().await;
}

/// Raw SQL that has more rows than were asked for doesn't cost the connection, unless they
/// never end.
#[tokio::test]
async fn first_keeps_the_connection() {
    let server = server("first").await;
    let db = &single(&server);
    let before = connection(db).await;
    for _ in 0..3 {
        let first = sql("SELECT TOP (50) column_id FROM sys.all_columns ORDER BY column_id");
        assert_eq!(first.first::<i64>(db).await.unwrap(), Some(1));
        let several = sql("SELECT 1 UNION ALL SELECT 2").one::<i64>(db).await;
        assert!(matches!(several, Err(Error::TooManyRows)));
    }
    assert_eq!(connection(db).await, before);
    let endless = sql("WITH t AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM t) \
                       SELECT n FROM t OPTION (MAXRECURSION 0)");
    let first = tokio::time::timeout(Duration::from_secs(10), endless.first::<i64>(db));
    assert_eq!(first.await.expect("it reads only the first").unwrap(), Some(1));
    assert_eq!(count(db).await, 0);
    // What writes is waited for.
    let many = sql("INSERT INTO notes (id, body) OUTPUT INSERTED.id \
                    SELECT TOP (5000) ROW_NUMBER() OVER (ORDER BY name), 'x' FROM sys.all_columns");
    assert!(many.first::<i64>(db).await.unwrap().is_some());
    assert_eq!(count(db).await, 5000);
    db.clone().close().await.unwrap();
    server.end().await;
}

/// The server closes connections that nobody uses for long, and all of them when it restarts.
#[tokio::test]
async fn connections_that_the_server_closed() {
    let server = server("killed").await;
    let db = &single(&server);
    for _ in 0..3 {
        let id: i64 = sql("SELECT @@SPID").one(db).await.unwrap();
        sql(format!("KILL {id}")).execute(&server.db).await.unwrap();
        tokio::time::sleep(SOON).await;
        assert_eq!(count(db).await, 0);
    }
    // In the middle of a transaction, nothing is saved, and that is said.
    let saved = db
        .write(async |tx| {
            insert!(Note { id: 1, body: "x" }).run(&tx).await?;
            let id: i64 = sql("SELECT @@SPID").one(&tx).await?;
            sql(format!("KILL {id}")).execute(&server.db).await?;
            let _ = insert!(Note { id: 2, body: "x" }).run(&tx).await;
            let _ = insert!(Note { id: 3, body: "x" }).run(&tx).await;
            Ok(())
        })
        .await;
    assert!(saved.is_err());
    assert_eq!(count(db).await, 0);
    // Whether a commit without an answer was saved, nobody knows.
    let tx = db.begin().await.unwrap();
    insert!(Note { id: 1, body: "x" }).run(&tx).await.unwrap();
    let id: i64 = sql("SELECT @@SPID").one(&tx).await.unwrap();
    sql(format!("KILL {id}")).execute(&server.db).await.unwrap();
    assert_eq!(tx.commit().await.unwrap_err().kind(), Some(&ErrorKind::OutcomeUnknown));
    db.clone().close().await.unwrap();
    server.end().await;
}

#[tokio::test]
#[queries]
async fn tables_that_change() {
    let server = server("changes").await;
    let db = &single(&server);
    let other = &server.db;
    let add = |ids: std::ops::Range<i64>| insert!(Note { id, body: "x" } for id in ids);
    let tags = || notes().order_by(|n| n.id).select(|n| (n.id, n.tag)).to_vec(db);
    add(1..2).returning(|n| n.body).to_vec(db).await.unwrap();
    tags().await.unwrap();
    sql("ALTER TABLE notes ALTER COLUMN body VARCHAR(20) NOT NULL").execute(other).await.unwrap();
    assert_eq!(add(2..5).returning(|n| n.body).to_vec(db).await.unwrap().len(), 3);
    assert_eq!(tags().await.unwrap().len(), 4);
    let far = 5_000_000_000;
    let note = |id: i64| notes().filter(|n| n.id == id);
    assert_eq!(note(far).count(db).await.unwrap(), 0);
    assert!(insert!(Note { id: far, body: "" }).run(db).await.is_err());
    let wider = "ALTER TABLE notes DROP CONSTRAINT [KEY]; \
                 ALTER TABLE notes ALTER COLUMN id BIGINT NOT NULL";
    let key: String = sql("SELECT name FROM sys.key_constraints WHERE type = 'PK' \
                           AND parent_object_id = OBJECT_ID('notes')")
    .one(other)
    .await
    .unwrap();
    sql(wider.replace("KEY", &key)).execute(other).await.unwrap();
    insert!(Note { id: far, body: "" }).run(db).await.unwrap();
    assert_eq!(note(far).count(db).await.unwrap(), 1);
    // A trigger that comes later, also in a transaction.
    let trigger = "CREATE TRIGGER t ON notes AFTER INSERT AS SELECT id FROM inserted WHERE 1 = 0";
    sql(trigger).execute(other).await.unwrap();
    let made = db.write(async |tx| {
        add(10..11).run(&tx).await?;
        tx.nested(async |tx| add(11..13).returning(|n| n.id).to_vec(&tx).await).await
    });
    assert_eq!(made.await.unwrap(), [11, 12]);
    server.end().await;
}

/// What a call leaves on its connection, however it is written. T-SQL needs nothing between two
/// statements, not even a space after some words.
#[tokio::test]
async fn hidden_changes_of_the_connection() {
    let server = server("hidden").await;
    let db = &single(&server);
    let name: String = sql("SELECT DB_NAME()").one(db).await.unwrap();
    sql("CREATE PROCEDURE who AS EXEC sp_set_session_context 'who', 'ann'")
        .execute(db)
        .await
        .unwrap();
    let keys = "CREATE MASTER KEY ENCRYPTION BY PASSWORD = 'Not-a-secret-1';
        CREATE CERTIFICATE own WITH SUBJECT = 'a test';
        CREATE SYMMETRIC KEY hidden WITH ALGORITHM = AES_256 ENCRYPTION BY CERTIFICATE own";
    sql(keys).execute(db).await.unwrap();
    let state = "SELECT CONCAT(DB_NAME(), ' ', CONVERT(VARCHAR(50), SESSION_CONTEXT(N'who')), ' ',
        CURSOR_STATUS('global', 'mine'), ' ', (SELECT COUNT(*) FROM sys.openkeys), ' ',
        @@TRANCOUNT, ' ', CONVERT(VARCHAR(10), CONTEXT_INFO(), 1), ' ', @@OPTIONS, ' ',
        @@LOCK_TIMEOUT, ' ', @@DATEFIRST, ' ', @@LANGUAGE, ' ', @@TEXTSIZE, ' ',
        OBJECT_ID('tempdb..#mine'), ' ', deadlock_priority, ' ', row_count, ' ',
        transaction_isolation_level, ' ', date_format)
        FROM sys.dm_exec_sessions WHERE session_id = @@SPID";
    let clean: String = sql(state).one(db).await.unwrap();
    assert_eq!(clean.split(' ').next(), Some(&name[..]));
    for text in [
        "SELECT 1; USE [master]",
        "SELECT 1 USE master",
        "SELECT 1USE[master]",
        "SELECT '[' USE master SELECT ']'",
        "SELECT 1/*]*/USE/**/master",
        "SELECT 1; EXEC[dbo].[who]",
        "SELECT 1; EXEC(N'dbo.who')",
        "SELECT 1; DECLARE mine CURSOR GLOBAL FOR SELECT 1",
        "SELECT 1; DECLARE mine CURSOR FOR SELECT 1; OPEN mine",
        "SELECT 1; OPEN SYMMETRIC KEY hidden DECRYPTION BY CERTIFICATE own",
        "SELECT 1; SET CONTEXT_INFO 0x55",
        "SELECT 1; SET LANGUAGE Deutsch; SET DATEFIRST 3; SET DATEFORMAT ymd",
        "SELECT 1; SET LOCK_TIMEOUT 7; SET TEXTSIZE 10; SET DEADLOCK_PRIORITY HIGH",
        "SELECT 1; SET TRANSACTION ISOLATION LEVEL SERIALIZABLE; SET XACT_ABORT OFF",
        "SELECT 1; SET IMPLICIT_TRANSACTIONS ON; SET ANSI_NULLS OFF; SET NOCOUNT ON",
        "SELECT 1; CREATE TABLE #mine (a INT)",
        "SELECT 1; EXEC sp_getapplock 'mine', 'Exclusive', 'Session'",
    ] {
        sql(text).to_vec::<Option<String>>(db).await.unwrap_or_default();
        assert_eq!(sql(state).one::<String>(db).await.unwrap(), clean, "after {text}");
    }
    // The next `first` would find fewer rows, and the next insert another key.
    sql("CREATE TABLE numbered (id INT IDENTITY)").execute(db).await.unwrap();
    let hidden = "SELECT 1; SET ROWCOUNT 1; SET IDENTITY_INSERT numbered ON";
    sql(hidden).to_vec::<i64>(db).await.unwrap();
    let two: Vec<i64> = sql("SELECT 1 UNION ALL SELECT 2").to_vec(db).await.unwrap();
    assert_eq!(two.len(), 2);
    assert!(sql("INSERT INTO numbered (id) VALUES (5)").execute(db).await.is_err());
    // What only looks like it costs nothing.
    let id = connection(db).await;
    let _: Option<String> = sql("SELECT 'USE master' AS [use]").one(db).await.unwrap();
    assert_eq!(connection(db).await, id);
    db.clone().close().await.unwrap();
    server.end().await;
}

/// Handwritten SQL with several statements.
#[tokio::test]
async fn scripts() {
    let server = server("scripts").await;
    let db = &server.db;
    let add = |id: i64| format!("INSERT INTO notes (id, body) VALUES ({id}, 'x')");
    // It stops at the first error.
    for start in ["", "DECLARE @a INT = 1;", "SET LOCK_TIMEOUT 1000;"] {
        let wrong = format!("{start} {}; {}; {}", add(1), add(1), add(2));
        assert!(sql(&wrong).execute(db).await.unwrap_err().is_unique_violation());
        assert_eq!(count(db).await, 1, "{start}");
        let nested = db.write(async |tx| {
            let part = tx.nested(async |tx| {
                sql("DELETE notes").execute(&tx).await?;
                sql(&wrong).execute(&tx).await
            });
            assert!(part.await.unwrap_err().is_unique_violation());
            assert_eq!(notes().count(&tx).await?, 1);
            sql("DELETE notes").execute(&tx).await
        });
        assert_eq!(nested.await.unwrap(), 1);
    }
    // How many rows the last statement changed.
    for (text, expected) in [
        ("INSERT INTO notes (id, body) VALUES (1, ''), (2, '')", 2),
        ("DECLARE @id INT = 1; UPDATE notes SET body = 'y' WHERE id = @id", 1),
        ("SET LOCK_TIMEOUT 50; UPDATE notes SET body = 'z'", 2),
        ("EXEC sp_executesql N'UPDATE notes SET body = ''z'' '", 2),
        ("CREATE TABLE more (a INT)", 0),
        ("IF 1 = 1 DELETE notes", 2),
    ] {
        assert_eq!(sql(text).execute(db).await.unwrap(), expected, "{text}");
    }
    // A temporary table lasts as long as the transaction.
    db.write(async |tx| {
        sql("CREATE TABLE #mine (a INT)").execute(&tx).await?;
        sql("INSERT INTO #mine VALUES (@P1)").bind(5).execute(&tx).await?;
        assert_eq!(sql("SELECT a FROM #mine").one::<i64>(&tx).await?, 5);
        Ok(())
    })
    .await
    .unwrap();
    // NULL of every kind can be bound.
    let bytes = sql("SELECT DATALENGTH(@P1), @P2").bind(None::<Vec<u8>>).bind(None::<bool>);
    let bytes: (Option<i64>, Option<bool>) = bytes.one(db).await.unwrap();
    assert_eq!(bytes, (None, None));
    server.end().await;
}

#[tokio::test]
#[queries]
async fn upserts_report_other_conflicts() {
    let server = server("upserts").await;
    let db = &server.db;
    insert!(Note { id: 1, body: "a", tag: "t" }).run(db).await.unwrap();
    upsert!(Note { id: 1, body: "b" } keep body).run(db).await.unwrap();
    assert_eq!(notes().one(db).await.unwrap().body, "a");
    // Not the row it looks for, but another one with the same tag.
    let clash = upsert!(Note { id: 2, body: "b", tag: "t" } keep body, tag).run(db).await;
    let clash = clash.unwrap_err();
    assert!(clash.is_unique_violation() && clash.violates("notes_tag"), "{clash:?}");
    // In a list, everything before it is undone too.
    let tags = [(5, None), (6, Some("t")), (7, None)];
    let list = upsert!(Note { id: t.0, body: "b", tag: t.1.map(str::to_owned) } for t in tags);
    assert!(list.run(db).await.unwrap_err().is_unique_violation());
    assert_eq!(count(db).await, 1);
    server.end().await;
}

/// Leaving out rows that exist looks at every unique key, and hides no other error.
#[tokio::test]
#[queries]
async fn rows_left_out() {
    let server = server("ignored").await;
    let db = &server.db;
    insert!(Note { id: 1, body: "a", tag: "t" }).run(db).await.unwrap();
    let list = [(1, "x"), (2, "t"), (3, "u"), (3, "v"), (4, "u"), (5, "w")];
    let some = insert!(Note { id: l.0, body: "", tag: l.1 } for l in list).or_ignore();
    assert_eq!(some.clone().run(db).await.unwrap(), 2);
    assert_eq!(some.returning(|n| n.id).to_vec(db).await.unwrap(), [0_i64; 0]);
    let ids = notes().order_by(|n| n.id).select(|n| n.id).to_vec(db).await.unwrap();
    assert_eq!(ids, [1, 3, 5]);
    // The transaction goes on.
    let added = db.write(async |tx| {
        let none = insert!(Note { id: 1, body: "" }).or_ignore().run(&tx).await?;
        Ok((none, insert!(Note { id: 6, body: "" }).or_ignore().run(&tx).await?))
    });
    assert_eq!(added.await.unwrap(), (0, 1));
    let far = insert!(Note { id, body: "" } for id in [7, 5_000_000_000, 8]).or_ignore();
    assert!(far.run(db).await.unwrap_err().to_string().contains("overflow"));
    assert_eq!(notes().filter(|n| n.id == 7).count(db).await.unwrap(), 0);
    // A trigger's own clash is about other rows.
    let trigger = "CREATE TRIGGER again ON notes AFTER INSERT AS BEGIN
        SET NOCOUNT ON;
        IF EXISTS (SELECT 1 FROM inserted WHERE count = 1)
            INSERT INTO notes (id, body) VALUES (1, '');
    END";
    sql(trigger).execute(db).await.unwrap();
    for in_transaction in [false, true] {
        let clash = insert!(Note { id: 20, body: "", count: 1 }).or_ignore();
        let error = if in_transaction {
            db.write(async |tx| clash.clone().run(&tx).await).await
        } else {
            clash.run(db).await
        };
        assert!(error.unwrap_err().to_string().contains("(in again)"));
    }
    server.end().await;
}

/// The row arrives before the server finds out that it can't keep it.
#[tokio::test]
async fn a_late_error_isnt_lost() {
    let server = server("late").await;
    let db = &server.db;
    let add = "INSERT INTO notes (id, body, count) OUTPUT INSERTED.id \
               SELECT TOP (3000) n, '', 1 / (2999 - n) FROM \
               (SELECT ROW_NUMBER() OVER (ORDER BY object_id) AS n FROM sys.all_columns) x";
    assert!(sql(add).first::<i64>(db).await.is_err());
    assert_eq!(count(db).await, 0);
    server.end().await;
}

#[tokio::test]
async fn a_cancelled_read_ends_its_transaction() {
    let server = server("read").await;
    let db = &single(&server);
    let later = db.read(async |tx| {
        let waiting = sql("WAITFOR DELAY '00:01:00'; SELECT 1").one::<i64>(&tx);
        assert!(tokio::time::timeout(SOON, waiting).await.is_err());
        notes().count(&tx).await
    });
    assert!(later.await.unwrap_err().to_string().contains("cancelled"));
    assert_eq!(count(db).await, 0);
    db.clone().close().await.unwrap();
    server.end().await;
}

/// Without tokio's timers a connection can't be cleaned in time, so it must not come back.
#[test]
fn a_runtime_without_timers() {
    let timers = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let server = timers.block_on(server("timers"));
    let url = format!("{}&pool_max=1", server.url);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_io().build().unwrap();
    runtime.block_on(async {
        let db = Db::connect(&url).unwrap();
        let tx = db.begin().await.unwrap();
        insert!(Note { id: 1, body: "undone" }).run(&tx).await.unwrap();
        drop(tx);
        let _: Option<i64> = sql("SELECT 1 UNION ALL SELECT 2").first(&db).await.unwrap();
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
    assert_eq!(count(db).await, 0);
    let tx = db.begin().await.unwrap();
    insert!(Note { id: 3, body: "a" }).run(&tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(count(db).await, 1);
    server.end().await;
}

/// `db.read` sees one moment, or says why it can't.
#[tokio::test]
#[queries]
async fn reads_see_one_moment_or_fail() {
    let server = server("moment").await;
    let db = &server.db;
    insert!(Note { id, body: "x" } for id in 1..=2).run(db).await.unwrap();
    let both = async |tx: ReadTx| {
        let before = notes().count(&tx).await?;
        // The writer doesn't wait for this, and this doesn't see it.
        notes().filter(|n| n.id == 1).delete(db).await?;
        Ok((before, notes().count(&tx).await?, notes().filter(|n| n.id == 1).count(&tx).await?))
    };
    assert_eq!(db.read(both).await.unwrap(), (2, 2, 1));
    assert_eq!(count(db).await, 1);
    sql("ALTER DATABASE CURRENT SET ALLOW_SNAPSHOT_ISOLATION OFF").execute(db).await.unwrap();
    let error = db.read(async |tx| notes().count(&tx).await).await.unwrap_err().to_string();
    assert!(error.contains("ALTER DATABASE CURRENT SET ALLOW_SNAPSHOT_ISOLATION ON"), "{error}");
    server.end().await;
}

/// A value that somebody changed after a snapshot saw it.
#[tokio::test]
#[queries]
async fn conflicts_of_every_kind() {
    let server = server("conflicts").await;
    let db = &server.db;
    insert!(Note { id, body: "x", count: 0 } for id in 1..=2).run(db).await.unwrap();
    let one = |id: i64| notes().filter(|n| n.id == id);
    let tries = std::sync::atomic::AtomicU32::new(0);
    // A snapshot that writes, which only handwritten SQL can begin.
    db.write(async |tx| {
        let first = tries.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0;
        if first {
            sql("COMMIT; SET TRANSACTION ISOLATION LEVEL SNAPSHOT; BEGIN TRANSACTION")
                .execute(&tx)
                .await?;
            one(1).one(&tx).await?;
            one(1).update(db, |n| [n.count.set(7)]).await?;
        }
        one(1).update(&tx, |n| [n.count.set(8)]).await
    })
    .await
    .unwrap();
    assert_eq!(tries.load(std::sync::atomic::Ordering::Relaxed), 2);

    // Two that wait for each other: one is told, and both end.
    let cross = async |first: i64, second: i64| {
        db.write(async |tx| {
            one(first).update(&tx, |n| [n.count.set(n.count + 1)]).await?;
            tokio::time::sleep(Duration::from_millis(100)).await;
            one(second).update(&tx, |n| [n.count.set(n.count + 1)]).await
        })
        .await
    };
    let (a, b) = tokio::join!(cross(1, 2), cross(2, 1));
    a.unwrap();
    b.unwrap();
    assert_eq!(notes().sum(db, |n| n.count).await.unwrap(), Some(12));

    let held = db.begin().await.unwrap();
    one(1).update(&held, |n| [n.count.set(0)]).await.unwrap();
    let waiting = sql("SET LOCK_TIMEOUT 50; UPDATE notes SET count = 1").execute(db).await;
    assert_eq!(waiting.unwrap_err().kind(), Some(&ErrorKind::Conflict));
    held.rollback().await.unwrap();
    server.end().await;
}

/// Many at the same time, for one key and for keys side by side.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_upserts() {
    let server = server("racing").await;
    concurrent_upserts_once(&server.db).await;
    with_versions(&server).await;
    concurrent_upserts_once(&server.db).await;
    server.end().await;
}

#[queries]
async fn concurrent_upserts_once(db: &Db) {
    let workers: Vec<_> = (0..12)
        .map(|worker| {
            let db = db.clone();
            tokio::spawn(async move {
                for id in 0..40 {
                    upsert!(Note { id, body: "x", count: worker }).run(&db).await.unwrap();
                    let own = 1000 + id * 12 + worker;
                    upsert!(Note { id: own, body: "x" }).run(&db).await.unwrap();
                    insert!(Note { id: 5000 + id, body: "x" }).or_ignore().run(&db).await.unwrap();
                }
            })
        })
        .collect();
    for worker in workers {
        worker.await.unwrap();
    }
    assert_eq!(count(db).await, 40 + 40 * 12 + 40);

    // Lists in different orders wait for each other, and then one runs again.
    let workers: Vec<_> = (0..8)
        .map(|worker| {
            let db = db.clone();
            tokio::spawn(async move {
                let mut ids: Vec<i64> = (0..60).collect();
                if worker % 2 == 0 {
                    ids.reverse();
                }
                let list = |ids: &[i64]| upsert!(Note { id: *id, body: "y" } for id in ids);
                db.write(async |tx| list(&ids).run(&tx).await).await.unwrap();
            })
        })
        .collect();
    for worker in workers {
        worker.await.unwrap();
    }
    assert_eq!(notes().filter(|n| n.body == "y").count(db).await.unwrap(), 60);
}

/// A queue that several workers share: each row goes to one of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workers_share_a_queue() {
    let server = server("queue").await;
    workers_share_a_queue_once(&server.db).await;
    with_versions(&server).await;
    workers_share_a_queue_once(&server.db).await;
    server.end().await;
}

#[queries]
async fn workers_share_a_queue_once(db: &Db) {
    insert!(Note { id, body: "ready" } for id in 0..200).run(db).await.unwrap();
    let workers: Vec<_> = (0..8)
        .map(|_| {
            let db = db.clone();
            tokio::spawn(async move {
                let mut mine = Vec::new();
                loop {
                    let claimed = notes()
                        .filter(|n| n.body == "ready")
                        .order_by(|n| n.id)
                        .take(7)
                        .returning(|n| n.id)
                        .update(&db, |n| set!(n { body: "taken" }))
                        .await
                        .unwrap();
                    if claimed.is_empty() {
                        return mine;
                    }
                    mine.extend(claimed);
                }
            })
        })
        .collect();
    let mut all = Vec::new();
    for worker in workers {
        all.extend(worker.await.unwrap());
    }
    all.sort_unstable();
    assert_eq!(all, (0..200).collect::<Vec<i64>>());
}

/// Those who read a value and write it back, one after the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn locked_rows_with_versions() {
    let server = server("versions").await;
    with_versions(&server).await;
    let db = &server.db;
    insert!(Note { id: 1, body: "", count: 0 }).run(db).await.unwrap();
    let workers: Vec<_> = (0..6)
        .map(|_| {
            let db = db.clone();
            tokio::spawn(async move {
                for _ in 0..20 {
                    let add = db.write(async |tx| {
                        let n = notes().select(|n| n.count).for_update().one(&tx).await?;
                        let n = n.unwrap_or_default() + 1;
                        notes().everything().update(&tx, |n_| [n_.count.set(n)]).await
                    });
                    add.await.unwrap();
                }
            })
        })
        .collect();
    for worker in workers {
        worker.await.unwrap();
    }
    assert_eq!(notes().select(|n| n.count).one(db).await.unwrap(), Some(120));
    server.end().await;
}

/// Calls that are cancelled at any moment, on few connections. No answer may reach another
/// call, and no part of a transaction may be saved without the rest.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_at_any_time() {
    let server = server("anytime").await;
    let db = &Db::connect(&format!("{}&pool_max=3", server.url)).unwrap();
    let workers: Vec<_> = (0..8_i64)
        .map(|worker| {
            let db = db.clone();
            tokio::spawn(async move {
                let mut finished = 0;
                for round in 0..90_i64 {
                    let (own, long) =
                        (worker * 1000 + round, "é".repeat((round * 97 % 9000) as usize));
                    let call = async {
                        match round % 3 {
                            0 => {
                                let echo = sql("SELECT @P1, @P2 FROM (VALUES (1), (2)) x(a)");
                                let rows = echo.bind(own).bind(&long).to_vec::<(i64, String)>(&db);
                                assert_eq!(rows.await.unwrap(), vec![(own, long.clone()); 2]);
                            }
                            1 => {
                                let first = sql("SELECT @P1 UNION ALL SELECT -1").bind(own);
                                assert_eq!(first.first::<i64>(&db).await.unwrap(), Some(own));
                            }
                            _ => {
                                let two = async |tx: WriteTx| {
                                    for id in [own * 2, own * 2 + 1] {
                                        insert!(Note { id, body: &long, count: own })
                                            .run(&tx)
                                            .await?;
                                    }
                                    Ok(())
                                };
                                db.write(two).await.unwrap();
                            }
                        }
                    };
                    let time = Duration::from_micros((own as u64 * 7919) % 100_000);
                    finished += u32::from(tokio::time::timeout(time, call).await.is_ok());
                }
                finished
            })
        })
        .collect();
    let mut finished = 0;
    for worker in workers {
        finished += worker.await.unwrap();
    }
    assert!((100..700).contains(&finished), "{finished} calls finished");
    let halves =
        "SELECT COUNT(*) FROM (SELECT count FROM notes GROUP BY count HAVING COUNT(*) <> 2) x";
    assert_eq!(sql(halves).one::<i64>(db).await.unwrap(), 0);
    let left = "SELECT COUNT(*) FROM sys.dm_tran_active_transactions t \
                JOIN sys.dm_tran_session_transactions s ON s.transaction_id = t.transaction_id \
                WHERE s.session_id <> @@SPID AND s.session_id IN \
                    (SELECT session_id FROM sys.dm_exec_sessions WHERE database_id = DB_ID())";
    tokio::time::sleep(SOON).await;
    assert_eq!(sql(left).one::<i64>(db).await.unwrap(), 0);
    db.clone().close().await.unwrap();
    server.end().await;
}
