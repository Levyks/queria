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

fn add(db: &Db) -> Result<u64> {
    insert!(Meter { id: "m1", active: true }).run(db)
}

fn main() {}
