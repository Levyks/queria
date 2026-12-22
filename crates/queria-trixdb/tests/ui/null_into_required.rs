use queria_trixdb::prelude::*;

#[table("meters")]
struct Meter {
    #[key]
    id: String,
    model: Option<String>,
    phases: i64,
    #[default]
    active: bool,
}

#[queries]
fn clear(db: &Db) -> Result<u64> {
    meters().everything().update(db, |m| [m.phases.set(None)])
}

fn main() {}
