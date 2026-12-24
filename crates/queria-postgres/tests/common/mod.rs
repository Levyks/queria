//! Every test makes a database of its own on the server of `QUERIA_POSTGRES_URL`, such as
//! `postgres://postgres:secret@127.0.0.1:5432/postgres`, and drops it.

use queria_postgres::{Db, sql};

pub struct Server {
    pub db: Db,
    /// Without options.
    #[allow(dead_code, reason = "only some of the test programs need it")]
    pub url: String,
    root: Db,
    name: String,
}

impl Server {
    pub async fn new(name: &str) -> Server {
        let root = std::env::var("QUERIA_POSTGRES_URL").expect(
            "these tests need a Postgres server in QUERIA_POSTGRES_URL, for example of \
             `docker run -e POSTGRES_PASSWORD=secret -p 5432:5432 postgres`",
        );
        let name = format!("queria_test_{}_{name}", std::process::id());
        let (server, _) = root.rsplit_once('/').expect("the URL names a database");
        let url = format!("{server}/{name}");
        let root = Db::connect(&root).unwrap();
        sql(format!("CREATE DATABASE {name}")).execute(&root).await.unwrap();
        Server { db: Db::connect(&url).unwrap(), url, root, name }
    }

    pub async fn end(self) {
        self.db.close().await.unwrap();
        sql(format!("DROP DATABASE {} WITH (FORCE)", self.name)).execute(&self.root).await.unwrap();
    }
}
