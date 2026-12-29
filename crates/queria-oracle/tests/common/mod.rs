//! Every test makes a user of its own on the server of `QUERIA_ORACLE_URL`, such as
//! `oracle://system:secret@127.0.0.1:1521/FREEPDB1`, and drops it.

#![allow(dead_code, reason = "each of the test programs needs something else")]

use queria_oracle::__private::Own;
use queria_oracle::Db;

pub struct Server {
    pub db: Db,
    /// Of the test's own user, without options.
    pub url: String,
    own: Own,
}

impl Server {
    pub async fn new() -> Server {
        let url = std::env::var("QUERIA_ORACLE_URL").expect(
            "these tests need an Oracle server in QUERIA_ORACLE_URL, for example of \
             `docker run -e ORACLE_PASSWORD=secret -p 1521:1521 gvenzl/oracle-free:23-slim`",
        );
        let own = Own::new(&url).await.unwrap();
        Server { db: own.db.clone(), url: own.url.clone(), own }
    }

    /// A pool of one connection, so that every call gets the same.
    pub fn single(&self) -> Db {
        Db::connect(&format!("{}?pool_max=1", self.url)).unwrap()
    }

    /// Declares a column of JSON, which is a type of its own since version 21.
    pub async fn json(&self, column: &str) -> String {
        let sql = "SELECT version FROM product_component_version FETCH FIRST 1 ROWS ONLY";
        let version: String = queria_oracle::sql(sql).one(&self.db).await.unwrap();
        let version: u32 = version.split('.').next().unwrap().parse().unwrap();
        if version >= 21 {
            format!("{column} JSON")
        } else {
            format!("{column} CLOB CHECK ({column} IS JSON)")
        }
    }

    pub fn name(&self) -> &str {
        &self.own.name
    }

    /// A user who may see everything.
    pub fn admin(&self) -> Db {
        Db::connect(&std::env::var("QUERIA_ORACLE_URL").unwrap()).unwrap()
    }

    pub async fn end(self) {
        self.own.drop().await.unwrap();
    }
}
