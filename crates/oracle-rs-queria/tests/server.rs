//! Needs a server in QUERIA_ORACLE_URL, such as `oracle://system:secret@127.0.0.1:1521/FREEPDB1`.
//! Nothing stays behind.

use std::panic::{AssertUnwindSafe, resume_unwind};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use futures_util::FutureExt as _;
use oracle_rs::*;

fn config() -> Config {
    let url = std::env::var("QUERIA_ORACLE_URL").expect("QUERIA_ORACLE_URL");
    let (login, address) = url.trim_start_matches("oracle://").split_once('@').unwrap();
    let (user, password) = login.split_once(':').unwrap();
    let config: Config = address.split('?').next().unwrap().parse().unwrap();
    config.credentials(user, password).session("TIME_ZONE", "+00:00")
}

async fn connect() -> Connection {
    Connection::connect_with_config(config()).await.unwrap()
}

/// Runs a test with a table of its own, which is dropped also after a failure.
async fn with_table(
    connection: Connection,
    columns: &str,
    test: impl AsyncFnOnce(Connection, String),
) {
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let name = format!("queria_driver_{}_{number}", std::process::id());
    let sql = format!("CREATE TABLE {name} ({columns})");
    connection.execute(&sql, &[]).await.unwrap();
    let result = AssertUnwindSafe(test(connection, name.clone())).catch_unwind().await;
    let connection = connect().await;
    // The server may not have noticed yet that the test's connection is gone.
    connection.execute("ALTER SESSION SET DDL_LOCK_TIMEOUT = 30", &[]).await.unwrap();
    connection.execute(&format!("DROP TABLE {name} PURGE"), &[]).await.unwrap();
    result.unwrap_or_else(|panic| resume_unwind(panic));
}

fn number(ty: OracleType) -> Value {
    Value::Out(ty, 22)
}

#[tokio::test]
async fn every_row_arrives() {
    let connection = connect().await;
    // Columns that are the same as in the row before aren't sent again.
    let sql = "SELECT LEVEL, MOD(LEVEL, 2), RPAD('x', 1000, 'y'), NULL FROM dual WHERE LEVEL <= :1 CONNECT BY LEVEL <= :1";
    for count in [0, 1, 99, 100, 101, 2500] {
        let mut result = connection.query(sql, &[count.into()]).await.unwrap();
        let mut rows = std::mem::take(&mut result.rows);
        while result.has_more_rows {
            result = connection.fetch_more(&result, 333).await.unwrap();
            rows.append(&mut result.rows);
        }
        assert_eq!(rows.len() as i64, count);
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row[0].as_i64(), Some(i as i64 + 1));
            assert_eq!(row[1].as_i64(), Some((i as i64 + 1) % 2));
            assert_eq!(row[2].as_str().unwrap().len(), 1000);
            assert!(row[3].is_null());
        }
    }
}

#[tokio::test]
async fn errors_have_numbers_and_leave_the_connection_usable() {
    let connection = connect().await;
    let Err(Error::Oracle(e)) = connection.query("SELECT nope FROM dual", &[]).await else {
        panic!("it can't work");
    };
    assert_eq!((e.code, e.position), (904, Some(7)));
    assert!(e.message.starts_with("ORA-00904"), "{}", e.message);
    let result = connection.query("SELECT 1 FROM dual", &[]).await.unwrap();
    assert_eq!(result.rows[0][0].as_i64(), Some(1));
    let error = connection.query("SELECT :1 FROM dual", &[]).await.unwrap_err();
    assert_eq!(error.to_string(), "the statement has 1 parameters, not 0");
    // While rows are on their way.
    let sql = "SELECT 10 / (150 - LEVEL) FROM dual CONNECT BY LEVEL < 1000";
    let result = connection.query(sql, &[]).await.unwrap();
    let error = connection.fetch_more(&result, 100).await.unwrap_err();
    assert_eq!(error.code(), Some(1476));
    connection.ping().await.unwrap();

    // Making this one works, but it doesn't.
    let name = format!("queria_driver_broken_{}", std::process::id());
    let sql = format!("CREATE PROCEDURE {name} AS BEGIN nothing; END;");
    let broken = connection.execute(&sql, &[]).await.unwrap().compilation_errors;
    connection.execute(&format!("DROP PROCEDURE {name}"), &[]).await.unwrap();
    assert!(broken);

    let wrong = Connection::connect_with_config(config().credentials("nobody", "x")).await;
    assert_eq!(wrong.unwrap_err().code(), Some(1017));
    let Config { host, port, .. } = config();
    let wrong = Connection::connect_with_config(Config::new(host, port, "nowhere", "a", "b")).await;
    assert_eq!(wrong.unwrap_err().code(), Some(12514));
}

#[tokio::test]
async fn values_of_every_size() {
    let connection = Connection::connect_with_config(config().inline_lobs(true)).await.unwrap();
    with_table(
        connection,
        "id NUMBER, text CLOB, bytes BLOB, short VARCHAR2(4000)",
        async |connection, table| {
            let insert = &format!("INSERT INTO {table} VALUES (:1, :2, :3, :4)");
            let mut sizes = vec![
                0, 1, 32, 33, 252, 253, 4000, 4001, 32_767, 32_768, 100_000, 3_000_000, 34_000_000,
            ];
            // Longer and shorter ones with the same statement.
            sizes.extend([5, 40_000, 0]);
            let text =
                |size: usize| -> String { "aé€😀\u{0}".chars().cycle().take(size).collect() };
            for (id, size) in sizes.iter().enumerate() {
                let short = text((*size).min(300));
                let values =
                    [(id as i64).into(), text(*size).into(), vec![9u8; *size].into(), short.into()];
                connection.execute(insert, &values).await.unwrap();
            }
            for _ in 0..2 {
                let sql = &format!("SELECT text, bytes, short FROM {table} ORDER BY id");
                let result = connection.query(sql, &[]).await.unwrap();
                for (row, size) in result.rows.iter().zip(&sizes) {
                    if *size == 0 {
                        assert!(row.values().iter().all(Value::is_null));
                        continue;
                    }
                    assert_eq!(row[0].as_str(), Some(&*text(*size)));
                    assert!(matches!(&row[1], Value::Bytes(b) if b.len() == *size));
                    assert_eq!(row[2].as_str(), Some(&*text((*size).min(300))));
                }
                assert_eq!(result.rows.len(), sizes.len());
            }
        },
    )
    .await;
}

#[tokio::test]
async fn lobs_on_their_own() {
    let connection = connect().await;
    let text = "aé€😀".repeat(50_000);
    let lob = connection.create_lob(&text.clone().into()).await.unwrap();
    let sql =
        "SELECT :1, DBMS_LOB.GETLENGTH(:1), TO_BLOB(HEXTORAW('00ff')), TO_CLOB(NULL) FROM dual";
    let result = connection.query(sql, &[Value::Lob(lob.clone())]).await.unwrap();
    let row = &result.rows[0];
    let mut read = Vec::new();
    assert!(row[3].is_null());
    for i in [0, 2] {
        let Value::Lob(lob) = &row[i] else { panic!("{i}: {:?}", row[i]) };
        read.push(connection.read_lob(lob).await.unwrap());
    }
    assert_eq!(read[0].as_str(), Some(&*text));
    assert_eq!(row[1].as_i64(), Some(text.encode_utf16().count() as i64));
    assert!(matches!(&read[1], Value::Bytes(b) if b == &[0, 255]));
    connection.free_lob(lob).await.unwrap();
    let sql = "SELECT NVL(SUM(cache_lobs + nocache_lobs), 0) FROM v$temporary_lobs
               WHERE sid = SYS_CONTEXT('USERENV', 'SID')";
    let result = connection.query(sql, &[]).await.unwrap();
    // The one from `TO_BLOB`.
    assert!(result.rows[0][0].as_i64() <= Some(1));
}

#[tokio::test]
async fn types() {
    let connection = connect().await;
    let sql = "SELECT CAST(1.5 AS BINARY_DOUBLE), CAST(-1.5 AS BINARY_FLOAT), HEXTORAW('00ff'),
                      N'aé€😀', CAST('x' AS CHAR(3)), ROWID, DATE '-4712-01-01',
                      TIMESTAMP '2026-01-02 03:04:05.123456789',
                      TIMESTAMP '2026-01-02 03:04:05 -03:30',
                      TIMESTAMP '2026-01-02 03:04:05 Europe/Lisbon',
                      INTERVAL '1 02:03:04.5' DAY TO SECOND, INTERVAL '-1-2' YEAR TO MONTH,
                      123456789012345678901234567890.5, ROWIDTOCHAR(ROWID)
               FROM dual";
    let result = connection.query(sql, &[]).await.unwrap();
    let row = &result.rows[0];
    assert_eq!((row[0].as_f64(), row[1].as_f64()), (Some(1.5), Some(-1.5)));
    assert!(matches!(&row[2], Value::Bytes(b) if b == &[0, 255]));
    assert_eq!((row[3].as_str(), row[4].as_str()), (Some("aé€😀"), Some("x  ")));
    assert_eq!(row[5].as_str(), row[13].as_str());
    let date = |i: usize| match &row[i] {
        Value::Date(date) | Value::Timestamp(date) => *date,
        other => panic!("{other:?}"),
    };
    assert_eq!(date(6).year, -4712);
    assert_eq!((date(7).nanosecond, date(7).zone), (123_456_789, None));
    assert_eq!((date(8).hour, date(8).minute, date(8).zone), (6, 34, Some(Zone::Offset(-210))));
    assert!(matches!(date(9), DateTime { hour: 3, zone: Some(Zone::Region(_)), .. }));
    let interval = Interval { days: 1, nanoseconds: 7_384_500_000_000 };
    assert!(matches!(&row[10], Value::Interval(i) if *i == interval));
    assert_eq!(row[11].as_str(), Some("-01-02"));
    assert!(
        matches!(&row[12], Value::Number(n) if n.to_string() == "123456789012345678901234567890.5")
    );

    // What the server makes of the values that are sent.
    let sql = "SELECT DUMP(:1), DUMP(:2), DUMP(:3), TO_CHAR(:4, 'YYYY-MM-DD HH24:MI:SS.FF9'),
                      TO_CHAR(:5, 'YYYY-MM-DD HH24:MI:SS'), DUMP(:6), TO_CHAR(:7), :8, :9 FROM dual";
    let params = [
        "0.05".parse::<Number>().unwrap().into(),
        i64::MIN.into(),
        vec![1, 2].into(),
        Value::Timestamp(date(7)),
        Value::Date(date(7)),
        Value::NullOf(OracleType::Number),
        (-0.25).into(),
        Value::Timestamp(date(8)),
        Value::Interval(interval),
    ];
    for _ in 0..2 {
        let result = connection.query(sql, &params).await.unwrap();
        let row = &result.rows[0];
        assert_eq!(row[0].as_str(), Some("Typ=2 Len=2: 192,6"));
        assert_eq!(row[1].as_str(), Some("Typ=2 Len=12: 53,92,79,68,29,98,33,47,24,43,93,102"));
        assert_eq!(row[2].as_str(), Some("Typ=23 Len=2: 1,2"));
        assert_eq!(row[3].as_str(), Some("2026-01-02 03:04:05.123456789"));
        assert_eq!(row[4].as_str(), Some("2026-01-02 03:04:05"));
        assert_eq!((row[5].as_str(), row[6].as_str()), (Some("NULL"), Some("-2.5E-001")));
        assert!(matches!(&row[7], Value::Timestamp(back) if *back == date(8)));
        assert!(matches!(&row[8], Value::Interval(back) if *back == interval));
    }
}

#[tokio::test]
async fn filled_places() {
    let connection = connect().await;
    with_table(connection, "id NUMBER, name VARCHAR2(10)", async |connection, table| {
        let rows: Vec<_> = (0..1000)
            .map(|i| vec![i.into(), format!("n{i}").into(), number(OracleType::Number)])
            .collect();
        let insert =
            &format!("INSERT INTO {table} (id, name) VALUES (:1, :2) RETURNING id * 2 INTO :3");
        let result = connection.execute_batch(insert, &rows).await.unwrap();
        assert_eq!((result.rows_affected, result.outputs[0].len()), (1000, 1000));
        assert_eq!(result.outputs[0][999].as_i64(), Some(1998));

        let update =
            &format!("UPDATE {table} SET name = NULL WHERE id < :1 RETURNING id, name INTO :2, :3");
        for count in [2, 0, 300] {
            let places =
                [count.into(), number(OracleType::Number), Value::Out(OracleType::Varchar, 10)];
            let result = connection.execute(update, &places).await.unwrap();
            assert_eq!(
                (result.rows_affected, result.outputs[0].len()),
                (count as u64, count as usize)
            );
            assert!(result.outputs[1].iter().all(Value::is_null));
        }

        let block = "BEGIN :1 := UPPER(:2) || :2; :3 := 7; END;";
        let places = [Value::Out(OracleType::Varchar, 5), "ab".into(), number(OracleType::Number)];
        let result = connection.execute(block, &places).await.unwrap();
        assert_eq!(result.outputs[0][0].as_str(), Some("ABab"));
        assert_eq!(result.outputs[1][0].as_i64(), Some(7));
        let long = [places[0].clone(), "abc".into(), places[2].clone()];
        assert!(connection.execute(block, &long).await.is_err());
    })
    .await;
}

#[tokio::test]
async fn batches() {
    let connection = connect().await;
    with_table(
        connection,
        "id NUMBER PRIMARY KEY, name VARCHAR2(10)",
        async |connection, table| {
            let row = |i: i64, name: Option<&str>| vec![i.into(), name.into()];
            let insert = &format!("INSERT INTO {table} VALUES (:1, :2)");
            let rows: Vec<_> = (0..50_000).map(|i| row(i, (i % 3 > 0).then_some("name"))).collect();
            assert_eq!(
                connection.execute_batch(insert, &rows).await.unwrap().rows_affected,
                50_000
            );
            connection.commit().await.unwrap();
            let error = connection.execute_batch(insert, &[row(-1, None), row(1, None)]).await;
            let Err(Error::Oracle(e)) = error else { panic!("the row exists") };
            assert_eq!((e.code, e.worked, e.rows_affected), (1, 1, 1));
            assert!(connection.in_transaction());
            connection.rollback().await.unwrap();
            assert!(!connection.in_transaction());
            let sql = &format!("SELECT COUNT(*), COUNT(name) FROM {table}");
            let result = connection.query(sql, &[]).await.unwrap();
            assert_eq!(result.rows[0][0].as_i64(), Some(50_000));
            assert_eq!(result.rows[0][1].as_i64(), Some(33_333));
            // Closing undoes what isn't saved.
            let other = connect().await;
            other.execute(&format!("DELETE FROM {table}"), &[]).await.unwrap();
            other.close().await.unwrap();
            let result =
                connection.query(&format!("SELECT COUNT(*) FROM {table}"), &[]).await.unwrap();
            assert_eq!(result.rows[0][0].as_i64(), Some(50_000));
            let mixed = [vec![1.into(), "a".into()], vec!["b".into(), "a".into()]];
            let error = connection.execute_batch(insert, &mixed).await.unwrap_err();
            assert!(error.to_string().contains("parameter 1 is a Number"), "{error}");
        },
    )
    .await;
}

/// A server allows 300 open statements for each session, unless it was told otherwise.
#[tokio::test]
async fn old_statements_are_closed() {
    let connection = connect().await;
    for round in 0..2 {
        for i in 0..400 {
            let sql = format!("SELECT {i} FROM dual CONNECT BY LEVEL < 200");
            let result = connection.query(&sql, &[]).await;
            result.unwrap_or_else(|e| panic!("round {round}, {i}: {e}"));
        }
    }
}

#[tokio::test]
async fn a_cancelled_call_stops() {
    let connection = connect().await;
    let sid = "SELECT SYS_CONTEXT('USERENV', 'SID') FROM dual";
    let sid = connection.query(sid, &[]).await.unwrap().rows[0][0].clone();
    let endless = "SELECT COUNT(*) FROM all_objects, all_objects, all_objects";
    let call = connection.query(endless, &[]);
    assert!(tokio::time::timeout(Duration::from_millis(500), call).await.is_err());
    assert!(connection.is_closed());
    assert!(matches!(connection.query("SELECT 1 FROM dual", &[]).await, Err(Error::Closed)));

    let other = connect().await;
    let count = "SELECT COUNT(*) FROM v$session WHERE sid = :1";
    let sessions = async || {
        let result = other.query(count, std::slice::from_ref(&sid)).await.unwrap();
        result.rows[0][0].as_i64().unwrap()
    };
    assert_eq!(sessions().await, 1);
    connection.abort().await;
    for _ in 0..100 {
        if sessions().await == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the session is still there");
}

#[tokio::test]
async fn json_as_text() {
    let connection = connect().await;
    let nested = format!("{}1{}", "[".repeat(60), "]".repeat(60));
    let many: Vec<_> =
        (0..300).map(|i| format!("{{\"id\":{i},\"n{i}\":{i}.5,\"é\\n\":null}}")).collect();
    for json in [
        r#"{"a":1.5,"b":[true,false,{"c":"é😀\"\\"}],"big":12345678901234567890.123}"#,
        "[]",
        "{}",
        "null",
        "\"\"",
        "-0.05",
        &nested,
        &format!("[{}]", many.join(",")),
        &format!("\"{}\"", "w".repeat(1_000_000)),
    ] {
        let lob = connection.create_lob(&json.into()).await.unwrap();
        for _ in 0..2 {
            let sql = "SELECT JSON(:1), 1 FROM dual";
            let result = connection.query(sql, &[Value::Lob(lob.clone())]).await.unwrap();
            assert_eq!(result.rows[0][0].as_str(), Some(json));
            assert_eq!(result.rows[0][1].as_i64(), Some(1));
        }
    }
}

#[tokio::test]
async fn a_server_that_goes_away_is_noticed() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut near = config();
    let behind = (near.host.clone(), near.port);
    (near.host, near.port) = ("127.0.0.1".to_owned(), listener.local_addr().unwrap().port());
    let proxy = tokio::spawn(async move {
        let (mut near, _) = listener.accept().await.unwrap();
        let mut far = tokio::net::TcpStream::connect(behind).await.unwrap();
        let _ = tokio::io::copy_bidirectional(&mut near, &mut far).await;
    });
    let connection = Connection::connect_with_config(near).await.unwrap();
    connection.ping().await.unwrap();
    assert!(!connection.is_closed());
    proxy.abort();
    let _ = proxy.await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(connection.is_closed());
}

/// A server that encrypts, in front of the real one. As Oracle does, it starts with one key and
/// asks for another when its second process takes over.
#[cfg(feature = "tls")]
#[tokio::test]
async fn encrypted() {
    use std::sync::Arc;

    use rustls::pki_types::PrivateKeyDer;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};

    let own = rcgen::generate_simple_self_signed(["localhost".to_owned()]).unwrap();
    let file = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("localhost.pem");
    std::fs::write(&file, own.cert.pem()).unwrap();
    let key = PrivateKeyDer::try_from(own.signing_key.serialize_der()).unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![own.cert.der().clone()], key)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let real = config();
    let behind = (real.host.clone(), real.port);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let Ok(mut first) = acceptor.accept(stream).await else { continue };
            let mut packet = vec![0; 4096];
            let length = first.read(&mut packet).await.unwrap();
            assert!(packet[..length].windows(5).any(|w| w == b"TCPS)"));
            first.write_all(&[0, 8, 0, 0, 11, 8, 0, 0]).await.unwrap();
            first.flush().await.unwrap();
            let mut second = acceptor.accept(first.into_inner().0).await.unwrap();
            let mut plain = TcpStream::connect(behind.clone()).await.unwrap();
            tokio::spawn(async move {
                let _ = tokio::io::copy_bidirectional(&mut second, &mut plain).await;
            });
        }
    });
    let mut encrypted = real;
    (encrypted.host, encrypted.port) = ("localhost".to_owned(), port);
    let tls = TlsConfig::from_pem_file(file.to_str().unwrap()).unwrap();
    let connection = Connection::connect_with_config(encrypted.clone().tls(tls)).await.unwrap();
    let sql = "SELECT RPAD('x', 4000, 'x') FROM dual CONNECT BY LEVEL <= 100";
    assert_eq!(connection.query(sql, &[]).await.unwrap().rows.len(), 100);
    // Nobody vouches for this certificate.
    let error = Connection::connect_with_config(encrypted.tls(TlsConfig::new().unwrap())).await;
    assert!(error.unwrap_err().to_string().contains("certificate"));
}

/// A call can be given up at any moment, and the connection goes on.
#[tokio::test]
async fn cancelled_calls_and_going_on() {
    let statements = [
        "SELECT COUNT(*) FROM all_objects, all_objects, all_objects",
        "SELECT LEVEL, RPAD('x', 3000, 'y') FROM dual CONNECT BY LEVEL <= 100",
        "SELECT 1 / 0 FROM dual",
        "SELECT 7 FROM dual",
        "BEGIN RAISE_APPLICATION_ERROR(-20001, 'no'); END;",
    ];
    let mut connection = connect().await;
    let (mut cancelled, mut replaced) = (0, 0);
    for number in 0..1000_u64 {
        let sql = statements[number as usize % statements.len()];
        let soon = Duration::from_micros(number * 37 % 3000);
        let call = connection.execute(sql, &[]);
        if tokio::time::timeout(soon, call).await.is_err() {
            assert!(connection.is_closed());
            let recovers = connection.recover();
            let limit = Duration::from_secs(20);
            match tokio::time::timeout(limit, recovers).await.expect("it waits forever") {
                Ok(()) => cancelled += 1,
                // Too many statements were lost.
                Err(Error::Closed) => {
                    replaced += 1;
                    connection.abort().await;
                    connection = connect().await;
                }
                Err(e) => panic!("{e}"),
            }
        }
        let sql = format!("SELECT {number} FROM dual");
        let result = connection.query(&sql, &[]).await.unwrap();
        assert_eq!(result.rows[0][0].as_i64(), Some(number as i64));
    }
    assert!(cancelled > 200 && replaced < 20, "{cancelled} {replaced}");
}

/// For several rows, the server interrupts twice before it says what is wrong.
#[tokio::test]
async fn outputs_that_are_too_long() {
    with_table(connect().await, "id NUMBER, t VARCHAR2(20), b BLOB", async |connection, table| {
        let row = |id: i64| {
            let bytes = Value::Bytes(vec![1; 3000]);
            let place = |ty| Value::Out(ty, 32_767);
            vec![id.into(), "t".into(), bytes, place(OracleType::Varchar), place(OracleType::Raw)]
        };
        let sql = format!("INSERT INTO {table} VALUES (:1, :2, :3) RETURNING t, b INTO :4, :5");
        for count in 1..4 {
            let rows: Vec<_> = (0..count).map(row).collect();
            let call = connection.execute_batch(&sql, &rows);
            let result = tokio::time::timeout(Duration::from_secs(20), call).await;
            let error = result.expect("it waits forever").unwrap_err();
            assert!(error.to_string().contains("ORA-22835"), "{error}");
            connection.rollback().await.unwrap();
        }
        connection.ping().await.unwrap();
    })
    .await;
}

/// These arrive in the zone of the database, unless the server is told to convert them. It only
/// makes a difference if `SELECT DBTIMEZONE FROM dual` isn't UTC.
#[tokio::test]
async fn local_time_zones() {
    let columns = "id NUMBER, at TIMESTAMP(6) WITH LOCAL TIME ZONE, text CLOB";
    with_table(connect().await, columns, async |connection, table| {
        let sql = format!(
            "INSERT INTO {table} SELECT LEVEL, TIMESTAMP '2026-03-05 10:30:15.25 -02:00', 'x'
             FROM dual CONNECT BY LEVEL <= 250"
        );
        connection.execute(&sql, &[]).await.unwrap();
        connection.commit().await.unwrap();
        for columns in ["at", "at, text", "text, id, at"] {
            for _ in 0..3 {
                let sql = format!("SELECT {columns} FROM {table} WHERE id >= :1 ORDER BY id");
                for from in [1_i64, 200, 1000] {
                    let mut result = connection.query(&sql, &[from.into()]).await.unwrap();
                    let mut rows = std::mem::take(&mut result.rows);
                    while result.has_more_rows {
                        result = connection.fetch_more(&result, 70).await.unwrap();
                        rows.append(&mut result.rows);
                    }
                    assert_eq!(rows.len() as i64, (251 - from).max(0), "{columns}");
                    let place = columns.split(", ").position(|c| c == "at").unwrap();
                    for row in &rows {
                        let Value::Timestamp(at) = row[place] else { panic!("{row:?}") };
                        assert_eq!((at.day, at.hour, at.minute, at.second), (5, 12, 30, 15));
                    }
                }
            }
        }
    })
    .await;
}
