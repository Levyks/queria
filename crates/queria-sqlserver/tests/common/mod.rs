//! Every test makes a database of its own on the server of `QUERIA_SQLSERVER_URL`, such as
//! `sqlserver://sa:secret@127.0.0.1:1433?trust_server_certificate=true`, and drops it.

use queria_sqlserver::__private::{create_database, drop_database};
use queria_sqlserver::{Db, sql};

#[allow(dead_code, reason = "only some of the test programs need it")]
pub struct Server {
    pub db: Db,
    pub url: String,
    root: String,
    name: String,
}

#[allow(dead_code, reason = "only some of the test programs need it")]
impl Server {
    pub async fn new(name: &str) -> Server {
        let root = std::env::var("QUERIA_SQLSERVER_URL").expect(
            "these tests need a SQL Server in QUERIA_SQLSERVER_URL, such as \
             sqlserver://sa:secret@127.0.0.1:1433?trust_server_certificate=true",
        );
        let name = format!("queria_test_{}_{name}", std::process::id());
        create_database(&root, &name).await.unwrap();
        let (server, options) = root.split_once('?').unwrap_or((&root, ""));
        let url = format!("{}/{name}?{options}", server.trim_end_matches('/'));
        Server { db: Db::connect(&url).unwrap(), url, root, name }
    }

    pub async fn end(self) {
        self.db.close().await.unwrap();
        drop_database(&self.root, &self.name).await.unwrap();
    }
}

/// How often queries read an index of a table from end to end, and how often they looked
/// something up. What the server reads for itself doesn't count.
#[allow(dead_code, reason = "only some of the test programs need it")]
pub async fn uses(db: &Db, table: &str) -> (i64, i64) {
    let text = "SELECT COALESCE(SUM(user_scans), 0), COALESCE(SUM(user_seeks), 0)
                FROM sys.dm_db_index_usage_stats
                WHERE database_id = DB_ID() AND object_id = OBJECT_ID(@P1)";
    sql(text).bind(table).one(db).await.unwrap()
}
