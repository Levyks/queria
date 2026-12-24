use std::future::Future;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::panic::{AssertUnwindSafe, resume_unwind};

use futures_util::FutureExt as _;
use queria::{Migration, Result};

use crate::{Db, sql};

/// Runs a test on a database of its own, for `#[queria_postgres::test]`.
pub fn async_test<F: Future>(
    migrations: &[Migration<'_>],
    test: impl FnOnce(Db) -> F,
) -> F::Output {
    let url = std::env::var("QUERIA_POSTGRES_URL").expect(
        "this test needs a server in QUERIA_POSTGRES_URL, such as \
         postgres://postgres:secret@127.0.0.1:5432/postgres",
    );
    // Tests run at the same time, in one program or in several.
    let name = format!("queria_test_{:016x}", RandomState::new().build_hasher().finish());
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
    let result = runtime.expect("tokio can start").block_on(async {
        let command = async |text: String| -> Result<()> {
            let server = Db::connect(&url)?;
            sql(text).execute(&server).await?;
            server.close().await
        };
        command(format!("CREATE DATABASE {name}")).await.expect("can't make the test's database");
        let db = Db::sibling(&url, &name).expect("the URL worked before");
        let run = async {
            db.migrate(migrations).await.unwrap_or_else(|e| panic!("{e}"));
            test(db.clone()).await
        };
        // Also a test that fails leaves nothing behind.
        let result = AssertUnwindSafe(run).catch_unwind().await;
        if let Err(e) = command(format!("DROP DATABASE {name} WITH (FORCE)")).await {
            eprintln!("can't drop the test's database {name}: {e}");
        }
        result
    });
    result.unwrap_or_else(|panic| resume_unwind(panic))
}
