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
fn find(db: &Db) -> Result<Vec<Meter>> {
    meters().filter(|m| m.fases == 3).to_vec(db)
}

fn main() {}
