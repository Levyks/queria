use std::future::Future;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::panic::{AssertUnwindSafe, resume_unwind};
use std::time::{Duration, Instant};

use futures_util::FutureExt as _;
use queria::{Migration, Result};

use crate::{Db, sql};

/// What a user needs for having tables, views, triggers and so on.
const PRIVILEGES: &str = "CREATE SESSION, CREATE TABLE, CREATE VIEW, CREATE MATERIALIZED VIEW, \
                          CREATE SEQUENCE, CREATE PROCEDURE, CREATE TRIGGER, CREATE TYPE, \
                          CREATE SYNONYM, UNLIMITED TABLESPACE";

/// A new user on a server, which in Oracle is a schema of its own.
pub struct Own {
    pub db: Db,
    /// Its own URL, without options.
    pub url: String,
    pub name: String,
    server: String,
}

impl Own {
    pub async fn new(server: &str) -> Result<Self> {
        // Tests run at the same time, in one program or in several.
        let name = format!("QUERIA_TEST_{:016X}", random());
        let (db, password) = create_user(server, &name).await?;
        let address = server.rsplit('@').next().unwrap_or_default();
        let address = address.split('?').next().unwrap_or_default();
        let url = format!("oracle://{name}:{password}@{address}");
        Ok(Own { db, url, name, server: server.to_owned() })
    }

    /// Drops the user with everything it has.
    pub async fn drop(self) -> Result<()> {
        self.db.close().await?;
        drop_user(&self.server, &self.name).await
    }
}

fn random() -> u64 {
    RandomState::new().build_hasher().finish()
}

/// Makes a user, connects as that one and returns the password too.
pub async fn create_user(server: &str, name: &str) -> Result<(Db, String)> {
    let password = format!("p{:016x}", random());
    let admin = Db::connect(server)?;
    // This makes the user, or nothing if a privilege can't be given.
    let make = format!("GRANT {PRIVILEGES} TO {name} IDENTIFIED BY \"{password}\"");
    sql(make).execute(&admin).await?;
    admin.close().await?;
    Ok((Db::sibling(server, name, &password)?, password))
}

/// Drops a user with everything it has.
pub async fn drop_user(server: &str, name: &str) -> Result<()> {
    let server = Db::connect(server)?;
    let start = Instant::now();
    loop {
        match sql(format!("DROP USER {name} CASCADE")).execute(&server).await {
            Ok(_) => return server.close().await,
            Err(e) if start.elapsed() > Duration::from_secs(20) => return Err(e),
            // A connection that somebody left in the middle of something is still open.
            Err(_) => end_sessions(&server, name).await?,
        }
    }
}

async fn end_sessions(server: &Db, name: &str) -> Result<()> {
    let sessions = "SELECT sid || ',' || serial# FROM v$session WHERE username = UPPER(:1)";
    for session in sql(sessions).bind(name).to_vec::<String>(server).await? {
        // It may have ended by itself.
        let end = format!("ALTER SYSTEM KILL SESSION '{session}' IMMEDIATE");
        let _ = sql(end).execute(server).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    Ok(())
}

/// Runs a test in a schema of its own, for `#[queria_oracle::test]`.
pub fn async_test<F: Future>(
    migrations: &[Migration<'_>],
    test: impl FnOnce(Db) -> F,
) -> F::Output {
    let url = std::env::var("QUERIA_ORACLE_URL").expect(
        "this test needs a server in QUERIA_ORACLE_URL, and a user who may create others, such as \
         oracle://system:secret@127.0.0.1:1521/FREEPDB1",
    );
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
    let result = runtime.expect("tokio can start").block_on(async {
        let own = Own::new(&url).await.expect("can't make the test's user");
        let run = async {
            own.db.migrate(migrations).await.unwrap_or_else(|e| panic!("{e}"));
            test(own.db.clone()).await
        };
        // Also a test that fails leaves nothing behind.
        let result = AssertUnwindSafe(run).catch_unwind().await;
        let name = own.name.clone();
        if let Err(e) = own.drop().await {
            eprintln!("can't drop the test's user {name}: {e}");
        }
        result
    });
    result.unwrap_or_else(|panic| resume_unwind(panic))
}
