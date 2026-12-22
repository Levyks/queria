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
    db.read(|tx| insert!(Meter { id: "m1", phases: 3 }).run(tx))
}

fn main() {}
