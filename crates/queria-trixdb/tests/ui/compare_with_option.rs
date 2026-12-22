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
fn find(db: &Db, model: Option<String>) -> Result<Vec<Meter>> {
    meters().filter(|m| m.model == model).to_vec(db)
}

fn main() {}
