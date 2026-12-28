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

fn change(db: &Db, model: String) -> Result<u64> {
    meters().filter(|m| m.id.eq("m1")).update(db, |m| set!(m { model: &model, fases: 3 }))?;
    meters().filter(|m| m.id.eq("m1")).update(db, |m| set!(m { phases: "three" }))?;
    meters().filter(|m| m.id.eq("m1")).update(db, |m| set!(m { phases: 1, phases: 2 }))
}

fn main() {}
