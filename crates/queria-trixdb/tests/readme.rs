//! The examples of the README compile and do what it says.

use queria_trixdb as adapter;
use queria_trixdb::prelude::*;

pub const MIGRATIONS: &[queria_trixdb::Migration] =
    queria_trixdb::migrations!["migrations/V1__schema.sql"];

#[path = "shared/fixtures.rs"]
mod fixtures;
use fixtures::*;

#[queries]
mod repo {
    use super::*;

    fn failed(c: Changes) -> Cond {
        c.state == State::Failed && c.attempts >= 1
    }

    pub fn search(db: &Db, model: Option<&str>, only_failed: bool) -> Result<Vec<MeterSummary>> {
        let mut found = meters().filter(|m| m.phases == 3 || m.box_id.is_null());
        if let Some(model) = model {
            found = found.filter(|m| m.model == model);
        }
        if only_failed {
            found = found.filter(|m| m.changes().any(failed));
        }
        found
            .order_by(|m| m.asset_no)
            .take(50)
            .select(|m| {
                row!(MeterSummary {
                    m.id,
                    m.asset_no,
                    street: m.r#box().street,
                    failed: m.changes().filter(failed).count(),
                })
            })
            .to_vec(db)
    }

    pub fn busy(db: &Db) -> Result<Vec<Busy>> {
        changes()
            .group_by(|c| c.meter_id)
            .having(|g| g.count() > 1)
            .order_by(|g| g.key)
            .select(|g| row!(Busy { meter: g.key, total: g.count(), last: g.max(|c| c.seq) }))
            .to_vec(db)
    }

    pub fn joined(db: &Db) -> Result<Vec<(String, Option<i64>)>> {
        meters()
            .left_join(changes(), |m, c| c.meter_id == m.id)
            .select(|(m, c)| (m.id, c.seq))
            .to_vec(db)
    }
}

fn normalized(name: Expr<String>) -> Expr<String> {
    name.trim().to_lowercase()
}

sql_fn! {
    fn soundex(text: String) -> String = "SOUNDEX({0})";
}

#[queria_trixdb::test(MIGRATIONS)]
#[queries]
fn examples(db: Db) {
    fill(&db).unwrap();
    let found = repo::search(&db, Some("X"), true).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].street.as_deref(), found[0].failed), (Some("Oak"), 1));
    assert_eq!(repo::search(&db, None, false).unwrap().len(), 3);
    let busy = repo::busy(&db).unwrap();
    assert_eq!((busy[0].meter.as_str(), busy[0].total, busy[0].last), ("m1", 2, 4));
    assert_eq!(repo::joined(&db).unwrap().len(), 5);
    let same = meters().filter(|m| normalized(m.model.into()) == "x").count(&db).unwrap();
    assert_eq!(same, 2);
    let sound = meters().select(|m| soundex(m.model)).to_vec(&db).unwrap();
    assert_eq!(sound.len(), 3);
}
