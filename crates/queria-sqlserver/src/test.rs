use std::future::Future;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::panic::{AssertUnwindSafe, resume_unwind};
use std::time::Duration;

use futures_util::FutureExt as _;
use queria::{Error, Migration, Result};
use tiberius::error::Error as DriverError;

use crate::{Db, sql};

/// Runs a test on a database of its own, for `#[queria_sqlserver::test]`.
pub fn async_test<F: Future>(
    migrations: &[Migration<'_>],
    test: impl FnOnce(Db) -> F,
) -> F::Output {
    let url = std::env::var("QUERIA_SQLSERVER_URL").expect(
        "this test needs a server in QUERIA_SQLSERVER_URL, such as \
         sqlserver://sa:secret@127.0.0.1:1433?trust_server_certificate=true",
    );
    // Tests run at the same time, in one program or in several.
    let name = format!("queria_test_{:016x}", RandomState::new().build_hasher().finish());
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
    let result = runtime.expect("tokio can start").block_on(async {
        create_database(&url, &name).await.expect("can't make the test's database");
        let db = Db::sibling(&url, &name).expect("the URL worked before");
        let run = async {
            db.migrate(migrations).await.unwrap_or_else(|e| panic!("{e}"));
            test(db.clone()).await
        };
        // Also a test that fails leaves nothing behind.
        let result = AssertUnwindSafe(run).catch_unwind().await;
        if let Err(e) = drop_database(&url, &name).await {
            eprintln!("can't drop the test's database {name}: {e}");
        }
        result
    });
    result.unwrap_or_else(|panic| resume_unwind(panic))
}

/// Makes an empty database where `db.read` works.
pub async fn create_database(url: &str, name: &str) -> Result<()> {
    /// Error 1807: another database is being made from the same model.
    const MODEL_BUSY: u32 = 1807;
    let server = Db::connect(url)?;
    let create = format!("CREATE DATABASE [{name}]");
    let busy = |e: &Error| match e {
        Error::Database(e) => {
            let source = e.source.as_ref().and_then(|e| e.downcast_ref::<DriverError>());
            source.and_then(DriverError::code) == Some(MODEL_BUSY)
        }
        _ => false,
    };
    while let Err(e) = sql(&create).execute(&server).await {
        if !busy(&e) {
            return Err(e);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let snapshots = format!("ALTER DATABASE [{name}] SET ALLOW_SNAPSHOT_ISOLATION ON");
    sql(snapshots).execute(&server).await?;
    server.close().await
}

/// Drops a database, whoever still uses it.
pub async fn drop_database(url: &str, name: &str) -> Result<()> {
    let server = Db::connect(url)?;
    let alone = format!("ALTER DATABASE [{name}] SET SINGLE_USER WITH ROLLBACK IMMEDIATE");
    sql(format!("{alone}; DROP DATABASE [{name}]")).execute(&server).await?;
    server.close().await
}
