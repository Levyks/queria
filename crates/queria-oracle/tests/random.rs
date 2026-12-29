//! Random conditions give the rows that evaluating them in Rust gives, NULLs included. See
//! `common` for how to run it.

mod common;
#[path = "../../queria-trixdb/tests/conditions/mod.rs"]
mod conditions;

use common::Server;
use conditions::{numbers, round, rows};
use queria_oracle::prelude::*;

#[tokio::test]
async fn random_conditions() {
    let server = Server::new().await;
    let db = &server.db;
    sql("CREATE TABLE numbers (id NUMBER(9) PRIMARY KEY, a NUMBER(4) NOT NULL, b NUMBER,
         c VARCHAR2(10) NOT NULL)")
    .execute(db)
    .await
    .unwrap();
    let (mut r, mut rows) = rows();
    // Oracle has no empty text, and nothing here finds a space either.
    rows.iter_mut().filter(|row| row.c.is_empty()).for_each(|row| row.c.push(' '));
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
