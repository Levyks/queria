//! What every blocking adapter must do. See `shared` in `queria-trixdb`.

use std::sync::atomic::{AtomicU32, Ordering};

use queria_sqlite as adapter;
use queria_sqlite::{Db, Migration};

pub const MIGRATIONS: &[Migration] = queria_sqlite::migrations!["migrations/V1__schema.sql"];

#[path = "../../queria-trixdb/tests/shared/mod.rs"]
mod shared;

/// In memory, a database has a single connection.
fn concurrent() -> Db {
    static NUMBER: AtomicU32 = AtomicU32::new(0);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let db = Db::open(files::new(&format!("concurrent{number}"))).unwrap();
    db.migrate(MIGRATIONS).unwrap();
    db
}

mod files;
