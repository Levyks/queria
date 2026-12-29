//! Connecting to the server of the tests.

#![allow(dead_code, reason = "each of the test programs needs something else")]

use std::panic::{AssertUnwindSafe, resume_unwind};
use std::sync::atomic::{AtomicU32, Ordering};

use futures_util::FutureExt as _;
use oracle_rs::*;

pub fn config() -> Config {
    let url = std::env::var("QUERIA_ORACLE_URL").expect("QUERIA_ORACLE_URL");
    let (login, address) = url.trim_start_matches("oracle://").split_once('@').unwrap();
    let (user, password) = login.split_once(':').unwrap();
    let config: Config = address.split('?').next().unwrap().parse().unwrap();
    config.credentials(user, password).session("TIME_ZONE", "+00:00")
}

pub async fn connect() -> Connection {
    Connection::connect_with_config(config()).await.unwrap()
}

pub async fn with_table(
    connection: Connection,
    columns: &str,
    test: impl AsyncFnOnce(Connection, String),
) {
    with_table_like(connection, &format!("({columns})"), test).await;
}

/// Runs a test with a table of its own, which is dropped also after a failure.
pub async fn with_table_like(
    connection: Connection,
    definition: &str,
    test: impl AsyncFnOnce(Connection, String),
) {
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let name = format!("queria_driver_{}_{number}", std::process::id());
    let sql = format!("CREATE TABLE {name} {definition}");
    connection.execute(&sql, &[]).await.unwrap();
    let result = AssertUnwindSafe(test(connection, name.clone())).catch_unwind().await;
    let connection = connect().await;
    // The server may not have noticed yet that the test's connection is gone.
    connection.execute("ALTER SESSION SET DDL_LOCK_TIMEOUT = 30", &[]).await.unwrap();
    connection.execute(&format!("DROP TABLE {name} PURGE"), &[]).await.unwrap();
    result.unwrap_or_else(|panic| resume_unwind(panic));
}
