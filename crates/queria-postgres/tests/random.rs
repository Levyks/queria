//! Random conditions give the rows that evaluating them in Rust gives, NULLs included. See
//! `common` for how to run it.

mod common;
#[path = "../../queria-trixdb/tests/conditions/mod.rs"]
mod conditions;

use common::Server;
use conditions::{numbers, round, rows};
use queria_postgres::prelude::*;

#[tokio::test]
async fn random_conditions() {
    let server = Server::new("random").await;
    let db = &server.db;
    // Smaller types than Rust's, so that parameters must adapt to them.
    sql("CREATE TABLE numbers (id integer PRIMARY KEY, a smallint NOT NULL, b integer,
         c varchar(10) NOT NULL)")
    .execute(db)
    .await
    .unwrap();
    let (mut r, rows) = rows();
    numbers().insert(db, &rows).await.unwrap();
    let mut found = 0;
    for number in 0..2000 {
        let (query, expected) = round(&mut r, &rows);
        let actual = query.clone().to_vec(db).await.unwrap();
        assert_eq!(actual, expected, "round {number}: {:?}", query.to_sql());
        found += actual.len();
    }
    assert!(found > 10_000, "the conditions hardly find anything: {found}");
    server.end().await;
}
