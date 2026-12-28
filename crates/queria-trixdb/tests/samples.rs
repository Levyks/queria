//! The SQL that the site's home page shows. See `docs/library`, which is written for SQLite.

extern crate queria_trixdb as queria_sqlite;

#[path = "../../../docs/library/src/samples.rs"]
mod samples;

#[test]
fn recorded_sql() {
    samples::check("trixdb");
}
