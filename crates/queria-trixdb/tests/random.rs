//! Random conditions give the rows that evaluating them in Rust gives, NULLs included.

mod conditions;

use conditions::{numbers, round, rows};
use queria_trixdb::prelude::*;
use queria_trixdb::test;

#[test]
fn random_conditions(db: Db) {
    sql("CREATE TABLE numbers (id BIGINT PRIMARY KEY, a BIGINT NOT NULL, b BIGINT,
         c VARCHAR(10) NOT NULL)")
    .execute(&db)
    .unwrap();
    let (mut r, rows) = rows();
    numbers().insert(&db, &rows).unwrap();
    let mut found = 0;
    for number in 0..2000 {
        let (query, expected) = round(&mut r, &rows);
        let actual = query.clone().to_vec(&db).unwrap();
        assert_eq!(actual, expected, "round {number}: {:?}", query.to_sql());
        found += actual.len();
    }
    assert!(found > 10_000, "the conditions hardly find anything: {found}");
}
