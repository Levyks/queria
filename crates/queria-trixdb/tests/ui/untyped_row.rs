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
mod q {
    use super::*;
    fn find(db: &Db) -> Result<Vec<Found>> {
        meters().select(|m| row!(Found { m.id, odd: strange(m.phases) })).to_vec(db)
    }
}

fn main() {}
