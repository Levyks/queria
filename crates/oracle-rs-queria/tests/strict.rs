//! What must not look as if it had worked, and values that mustn't arrive as others. Needs a
//! server, as `server.rs` does.

mod common;

use std::time::Duration;

use common::{config, connect, with_table, with_table_like};
use oracle_rs::*;

fn place(ty: OracleType) -> Value {
    Value::Out(ty, 100)
}

/// Runs something that shouldn't take long, and might wait forever.
async fn soon<T>(work: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), work).await.expect("it waits forever")
}

async fn one(connection: &Connection, sql: &str) -> Value {
    let mut result = connection.query(sql, &[]).await.unwrap();
    result.rows.remove(0).into_values().remove(0)
}

/// For a query, "no data found" is its end. For everything else it is an error.
#[tokio::test]
async fn no_data_found() {
    let connection = connect().await;
    let error = connection.execute("BEGIN RAISE NO_DATA_FOUND; END;", &[]).await.unwrap_err();
    assert_eq!(error.code(), Some(1403));
    with_table(connection, "id NUMBER", async |connection, table| {
        let trigger = format!(
            "CREATE TRIGGER {table}_t BEFORE INSERT ON {table} FOR EACH ROW
             DECLARE x NUMBER;
             BEGIN
                 IF :new.id = 9 THEN SELECT 1 INTO x FROM dual WHERE 1 = 0; END IF;
             END;"
        );
        connection.execute(&trigger, &[]).await.unwrap();
        let insert = format!("INSERT INTO {table} VALUES (:1)");
        let error = connection.execute(&insert, &[9.into()]).await.unwrap_err();
        assert_eq!(error.code(), Some(1403));
        let rows = [vec![1.into()], vec![9.into()], vec![2.into()]];
        let Err(Error::Oracle(e)) = connection.execute_batch(&insert, &rows).await else {
            panic!("the second failed");
        };
        assert_eq!((e.code, e.worked), (1403, 1));
        let count = one(&connection, &format!("SELECT COUNT(*) FROM {table}")).await;
        assert_eq!(count.as_i64(), Some(1));
    })
    .await;
}

/// The server keeps the plan of a statement for everybody, and with it the types that the
/// columns had when it ran with other parameters.
#[tokio::test]
async fn parameters_of_another_type() {
    let day = |nanosecond| DateTime {
        year: 2026,
        month: 1,
        day: 2,
        hour: 3,
        minute: 4,
        second: 5,
        nanosecond,
        zone: None,
    };
    let long = "1234567890123456789012345678901234567.8";
    let pairs: [(Value, Value); 6] = [
        (vec![1, 2].into(), "text".into()),
        (Value::Date(day(0)), Value::Timestamp(day(123_000_000))),
        (0.5.into(), long.parse::<Number>().unwrap().into()),
        (Value::Null, 5.into()),
        (Value::Null, "a longer text than the thirty-two bytes of a NULL".into()),
        ("text".into(), Value::Null),
    ];
    let warm = connect().await;
    for (i, (before, after)) in pairs.iter().enumerate() {
        let sql = format!("SELECT :1 AS same_{i}, :1 AS again FROM dual");
        let ask = async |connection: &Connection, value: &Value| {
            let result = connection.query(&sql, std::slice::from_ref(value)).await.unwrap();
            result.rows[0].values().to_vec()
        };
        for value in [before, after] {
            ask(&warm, value).await;
            ask(&connect().await, value).await;
        }
        let connection = connect().await;
        for value in [before, after, before, after] {
            let shown = |value: &Value| match value {
                Value::Integer(n) => format!("{:?}", Value::Number((*n).into())),
                other => format!("{other:?}"),
            };
            for found in ask(&connection, value).await {
                assert_eq!(shown(&found), shown(value), "{before:?} and then {after:?}");
            }
        }
    }
}

/// The rows of a result are its own, whatever else runs meanwhile.
#[tokio::test]
async fn results_side_by_side() {
    let config = config().statement_cache_size(1);
    let connection = Connection::connect_with_config(config).await.unwrap();
    // The second column is the same in many rows, so the server leaves it out.
    let sql = "SELECT LEVEL + :1, FLOOR(LEVEL / 1000) + :1 FROM dual CONNECT BY LEVEL <= 500";
    let numbers = |result: &QueryResult| -> Vec<_> {
        let rows = result.rows.iter();
        rows.map(|r| (r[0].as_i64().unwrap(), r[1].as_i64().unwrap())).collect()
    };
    let expected = |from: i64, base: i64, count: usize| -> Vec<_> {
        (from..500).take(count).map(|i| (i + 1 + base, base)).collect()
    };
    let first = connection.query(sql, &[0.into()]).await.unwrap();
    let second = connection.query(sql, &[7000.into()]).await.unwrap();
    for i in 0..3 {
        // Pushes both out of the cache.
        connection.query(&format!("SELECT {i} FROM dual"), &[]).await.unwrap();
    }
    let more = connection.fetch_more(&first, 50).await.unwrap();
    assert_eq!(numbers(&more), expected(100, 0, 50));
    let other = connection.fetch_more(&second, 60).await.unwrap();
    assert_eq!(numbers(&other), expected(100, 7000, 60));
    let more = connection.fetch_more(&more, 1000).await.unwrap();
    assert_eq!((numbers(&more), more.has_more_rows), (expected(150, 0, 350), false));
    // These rows were given out already, and the next ones don't belong to them.
    let error = connection.fetch_more(&second, 10).await.unwrap_err();
    assert!(matches!(error, Error::Data(_)), "{error:?}");
    let other = connection.fetch_more(&other, 1000).await.unwrap();
    assert_eq!(numbers(&other), expected(160, 7000, 340));
    let elsewhere = connect().await;
    let third = connection.query(sql, &[1.into()]).await.unwrap();
    assert!(matches!(elsewhere.fetch_more(&third, 10).await, Err(Error::Data(_))));
}

/// Rows whose arrival was given up are lost, and the next ones aren't taken for them.
#[tokio::test]
async fn rows_that_nobody_waited_for() {
    let connection = connect().await;
    let sql = "SELECT LEVEL, RPAD(LEVEL, 3000, LEVEL) FROM dual CONNECT BY LEVEL <= 20000";
    let mut cancelled = 0;
    for number in 0..60_u64 {
        let first = connection.query(sql, &[]).await.unwrap();
        let more = connection.fetch_more(&first, 1000);
        if tokio::time::timeout(Duration::from_micros(number * 50), more).await.is_ok() {
            continue;
        }
        cancelled += 1;
        soon(connection.recover()).await.unwrap();
        match connection.fetch_more(&first, 10).await {
            Err(Error::Data(_)) => {}
            // It was given up before anything was sent.
            Ok(rows) => assert_eq!(rows.rows[0][0].as_i64(), Some(101)),
            Err(e) => panic!("{e}"),
        }
    }
    assert!(cancelled > 5, "{cancelled}");
}

/// Also without a cache, and for results that nobody reads to their end.
#[tokio::test]
async fn cursors_are_closed() {
    for size in [0, 1] {
        let config = config().statement_cache_size(size);
        let connection = Connection::connect_with_config(config).await.unwrap();
        let bad = Value::Date(DateTime {
            year: 2026,
            month: 13,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
            nanosecond: 0,
            zone: None,
        });
        for i in 0..400 {
            let sql = format!("SELECT {i}, LEVEL FROM dual CONNECT BY LEVEL < 200");
            let result = connection.query(&sql, &[]).await;
            assert!(result.unwrap_or_else(|e| panic!("{size}, {i}: {e}")).has_more_rows);
            // What the server should close is told with the next call that is sent.
            let refused = connection.query("SELECT :1 FROM dual", std::slice::from_ref(&bad)).await;
            assert!(refused.is_err());
        }
    }
}

#[tokio::test]
async fn batches_of_blocks_and_queries() {
    let connection = connect().await;
    let block =
        "BEGIN :2 := :1 * 2; IF :1 = 5 THEN RAISE_APPLICATION_ERROR(-20001, 'no'); END IF; END;";
    let row = |n: i64| vec![n.into(), Value::Out(OracleType::Number, 22)];
    let result = connection.execute_batch(block, &[row(1), row(2), row(3)]).await.unwrap();
    let doubled: Vec<_> = result.outputs[0].iter().map(Value::as_i64).collect();
    assert_eq!(doubled, [Some(2), Some(4), Some(6)]);
    let Err(Error::Oracle(e)) = connection.execute_batch(block, &[row(1), row(5)]).await else {
        panic!("the second failed");
    };
    assert_eq!((e.code, e.worked), (20_001, 1));

    with_table(connect().await, "id NUMBER", async |connection, table| {
        let block = format!("BEGIN INSERT INTO {table} VALUES (:1); END;");
        for _ in 0..2 {
            let rows = [vec![1.into()], vec![Value::Null], vec![3.into()]];
            connection.execute_batch(&block, &rows).await.unwrap();
        }
        let sql = format!("SELECT COUNT(*) || ' ' || SUM(id) FROM {table}");
        assert_eq!(one(&connection, &sql).await.as_str(), Some("6 8"));
    })
    .await;

    // The server would end the session.
    let rows = [vec![1.into()], vec![2.into()]];
    let error = connection.execute_batch("SELECT :1 FROM dual", &rows).await;
    assert!(matches!(error, Err(Error::Data(_))));
    assert_eq!(one(&connection, "SELECT 5 FROM dual").await.as_i64(), Some(5));
}

#[tokio::test]
async fn impossible_values() {
    let good = DateTime {
        year: 2024,
        month: 2,
        day: 29,
        hour: 23,
        minute: 59,
        second: 59,
        nanosecond: 999_999_999,
        zone: None,
    };
    let columns =
        "a TIMESTAMP(9), b DATE, c TIMESTAMP(9) WITH TIME ZONE, d INTERVAL DAY(9) TO SECOND(9),
                   e BINARY_DOUBLE";
    with_table(connect().await, columns, async |connection, table| {
        let insert = |column: &str| format!("INSERT INTO {table} ({column}) VALUES (:1)");
        for bad in [
            DateTime { year: 0, ..good },
            DateTime { year: 20_000, ..good },
            DateTime { year: -4713, ..good },
            DateTime { month: 0, ..good },
            DateTime { month: 13, ..good },
            DateTime { day: 0, ..good },
            DateTime { day: 30, ..good },
            DateTime { year: 2100, ..good },
            DateTime { hour: 24, ..good },
            DateTime { minute: 60, ..good },
            DateTime { second: 60, ..good },
            DateTime { nanosecond: 1_000_000_000, ..good },
            DateTime { zone: Some(Zone::Offset(1000)), ..good },
        ] {
            for (column, value) in
                [("a", Value::Timestamp(bad)), ("b", Value::Date(bad)), ("c", Value::Timestamp(bad))]
            {
                if column == "b" && (bad.nanosecond > 999_999_999 || bad.zone.is_some()) {
                    continue;
                }
                let error = connection.execute(&insert(column), &[value]).await.unwrap_err();
                assert!(matches!(error, Error::Data(_)), "{bad:?}: {error}");
            }
        }
        for value in [good, DateTime { year: -4712, month: 1, day: 1, ..good }] {
            connection.execute(&insert("a"), &[Value::Timestamp(value)]).await.unwrap();
            let zoned = DateTime { zone: Some(Zone::Offset(-210)), ..value };
            connection.execute(&insert("c"), &[Value::Timestamp(zoned)]).await.unwrap();
        }

        let hours = |n: i64| n * 3600 * 1_000_000_000;
        for (sent, text) in [
            (Interval { days: 0, nanoseconds: hours(25) }, "+000000001 01:00:00.000000000"),
            (Interval { days: 2, nanoseconds: hours(-25) }, "+000000000 23:00:00.000000000"),
            (Interval { days: -1, nanoseconds: hours(-30) }, "-000000002 06:00:00.000000000"),
        ] {
            connection.execute(&insert("d"), &[Value::Interval(sent)]).await.unwrap();
            let sql = format!("SELECT TO_CHAR(d) FROM {table} WHERE d IS NOT NULL");
            let found = one(&connection, &sql);
            assert_eq!(found.await.as_str(), Some(text));
            connection.execute(&format!("DELETE FROM {table}"), &[]).await.unwrap();
        }
        let long = Value::Interval(Interval { days: 1_000_000_000, nanoseconds: 0 });
        assert!(matches!(connection.execute(&insert("d"), &[long]).await, Err(Error::Data(_))));

        for number in [-0.0, 0.0, f64::NAN, -f64::NAN] {
            connection.execute(&insert("e"), &[number.into()]).await.unwrap();
        }
        let sql = format!(
            "SELECT COUNT(CASE WHEN e = 0 THEN 1 END) || COUNT(CASE WHEN e = BINARY_DOUBLE_NAN THEN 1 END)
                 || COUNT(DISTINCT e) FROM {table}"
        );
        assert_eq!(one(&connection, &sql).await.as_str(), Some("222"));
    })
    .await;
}

/// These are refused, and the connection goes on.
#[tokio::test]
async fn columns_that_cannot_be_read() {
    let connection = connect().await;
    let table = "(id NUMBER PRIMARY KEY, x VARCHAR2(10)) ORGANIZATION INDEX";
    with_table_like(connection, table, async |connection, table| {
        connection.execute(&format!("INSERT INTO {table} VALUES (1, 'x')"), &[]).await.unwrap();
        for (sql, what) in [
            (format!("SELECT id, ROWID, x FROM {table}"), "ROWID"),
            ("SELECT 1, CAST('AAAAAAAAAAAAAAAAAA' AS UROWID) AS u, 2 FROM dual".to_owned(), "U"),
            ("SELECT 1, XMLTYPE('<a/>') AS y FROM dual".to_owned(), "XMLTYPE"),
            ("SELECT 1, CURSOR(SELECT 1 FROM dual) AS c FROM dual".to_owned(), "CURSOR"),
        ] {
            for _ in 0..2 {
                let error = soon(connection.query(&sql, &[])).await.unwrap_err();
                assert!(matches!(&error, Error::Data(e) if e.contains(what)), "{sql}: {error}");
                assert!(!connection.is_closed(), "{sql}");
            }
            // What came before belongs to the same transaction.
            let count = one(&connection, &format!("SELECT COUNT(*) FROM {table}")).await;
            assert_eq!(count.as_i64(), Some(1));
        }
    })
    .await;
}

#[tokio::test]
async fn what_blocks_fill() {
    let connection = connect().await;
    let boolean = Value::Out(OracleType::Boolean, 0);
    for (value, expected) in [("NULL", None), ("TRUE", Some(true)), ("FALSE", Some(false))] {
        let sql = format!("BEGIN :1 := {value}; END;");
        let result = connection.execute(&sql, std::slice::from_ref(&boolean)).await.unwrap();
        let found = match &result.outputs[0][0] {
            Value::Boolean(found) => Some(*found),
            other => {
                assert!(other.is_null(), "{other:?}");
                None
            }
        };
        assert_eq!(found, expected, "{value}");
    }
    // The other way round than the block has them.
    let block = "DECLARE x VARCHAR2(20); BEGIN x := :1; :2 := 'filled'; END;";
    let error = connection.execute(block, &[place(OracleType::Varchar), "in".into()]).await;
    assert!(matches!(&error, Err(Error::Data(e)) if e.contains("parameter 1")), "{error:?}");
    let connection = connect().await;
    let block = "DECLARE x VARCHAR2(20); BEGIN :2 := 'filled'; x := :1; END;";
    let error = connection.execute(block, &[place(OracleType::Varchar), "in".into()]).await;
    assert!(matches!(&error, Err(Error::Data(e)) if e.contains("parameter 2")), "{error:?}");
    let connection = connect().await;
    let both = connection.execute("BEGIN :1 := :1 || 'x'; END;", &["in".into()]).await;
    assert!(matches!(&both, Err(Error::Data(e)) if e.contains("IN OUT")), "{both:?}");
    // Rows that a block returns without a place for them.
    let connection = connect().await;
    let block = "DECLARE c SYS_REFCURSOR; BEGIN OPEN c FOR SELECT 1 FROM dual;
                 DBMS_SQL.RETURN_RESULT(c); END;";
    assert_eq!(connection.execute(block, &[]).await.unwrap_err().code(), Some(29_481));
    assert_eq!(one(&connection, "SELECT 5 FROM dual").await.as_i64(), Some(5));
    // Its value would come in the zone of the database, which isn't UTC everywhere.
    let local = [place(OracleType::TimestampLtz)];
    let local = connection.execute("BEGIN :1 := SYSTIMESTAMP; END;", &local).await;
    assert!(matches!(local, Err(Error::Data(_))));
}

#[tokio::test]
async fn returning_in_a_function() {
    with_table(connect().await, "id NUMBER, b NUMBER", async |connection, table| {
        let sql = format!(
            "INSERT ALL WHEN JSON_VALUE(:1, '$.a' RETURNING NUMBER) = 5 THEN
             INTO {table} (id) VALUES (:2) SELECT 1 FROM dual"
        );
        let values = ["{\"a\":5}".into(), 7.into()];
        assert_eq!(connection.execute(&sql, &values).await.unwrap().rows_affected, 1);
        let sql = format!(
            "UPDATE {table} SET b = JSON_VALUE(:1, '$.a' RETURNING NUMBER) RETURNING b INTO :2"
        );
        let values = ["{\"a\":5}".into(), place(OracleType::Number)];
        let result = connection.execute(&sql, &values).await.unwrap();
        assert_eq!(result.outputs[0][0].as_i64(), Some(5));
    })
    .await;
}

/// A password that was set for clients of version 11 only.
#[tokio::test]
async fn old_password() {
    use sha1::Digest as _;

    let admin = connect().await;
    let user = format!("QUERIA_OLD_{}", std::process::id());
    let password = "Tiger_é_11";
    let salt = [7_u8; 10];
    let hash = sha1::Sha1::new().chain_update(password).chain_update(salt).finalize();
    let hex: String = hash.iter().chain(&salt).map(|byte| format!("{byte:02X}")).collect();
    let make = format!("CREATE USER {user} IDENTIFIED BY VALUES 'S:{hex}'");
    admin.execute(&make, &[]).await.unwrap();
    admin.execute(&format!("GRANT CREATE SESSION TO {user}"), &[]).await.unwrap();
    let connected = Connection::connect_with_config(config().credentials(&user, password)).await;
    let wrong = Connection::connect_with_config(config().credentials(&user, "wrong")).await;
    let works = match &connected {
        Ok(connection) => one(connection, "SELECT USER FROM dual").await.as_str() == Some(&user),
        Err(e) => panic_later(e),
    };
    if let Ok(connection) = connected {
        connection.close().await.unwrap();
    }
    admin.execute(&format!("DROP USER {user}"), &[]).await.unwrap();
    assert!(works);
    assert_eq!(wrong.unwrap_err().code(), Some(1017));
}

fn panic_later(e: &Error) -> bool {
    eprintln!("{e}");
    false
}
