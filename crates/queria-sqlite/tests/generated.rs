//! What `queria generate` writes compiles, fits the database and works with links.

use queria_sqlite::prelude::*;
use queria_sqlite::test;

#[path = "../../queria-cli/tests/sqlite/src/schema.rs"]
mod schema;
use schema::*;

#[derive(Clone, Debug, PartialEq, Eq, SqlType)]
pub struct MeterId(pub String);

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    pub channels: Vec<u8>,
}

#[test(MIGRATIONS)]
#[queries]
fn generated_structs_work(db: Db) {
    db.check_schema(TABLES).unwrap();
    let in_box = insert!(MeterBox { asset_no: "7", r#type: "wall" }).id(&db).unwrap();
    let settings = Json(Settings { channels: vec![1, 2] });
    let id = || MeterId("m1".to_owned());
    insert!(Meter { id: id(), box_no: "7", old_box: in_box, settings: settings.clone() })
        .run(&db)
        .unwrap();
    assert_eq!(insert!(Change { meter_id: id(), hours: 36.0 }).id(&db).unwrap(), 1);
    insert!(MeterTag { meter_id: id(), tag } for tag in ["new", "old"]).run(&db).unwrap();
    let found = changes()
        .filter(|c| c.meter().r#box().r#type == "wall")
        .select(|c| (c.days, c.meter().old_box().asset_no, c.meter().settings, c.meter().active))
        .one(&db)
        .unwrap();
    assert_eq!(found, (Some(1.5), Some("7".to_owned()), settings, true));
    assert_eq!(meter_boxes().select(|b| b.meters_by_old_box().count()).one(&db).unwrap(), 1);
    assert_eq!(meters().select(|m| m.meter_tags().count()).one(&db).unwrap(), 2);
    let active = active_meters().one(&db).unwrap();
    assert_eq!((active.id.as_deref(), active.changes), (Some("m1"), 1));
    let refused = insert!(MeterBox { r#type: "" }).run(&db).unwrap_err().to_string();
    assert!(refused.contains("a box has a type; none was given"), "{refused}");

    let texts = [("Rust", "Typed queries"), ("SQL", "By hand")];
    insert!(Note { title: t.0, body: t.1 } for t in texts).run(&db).unwrap();
    let search = |words: &str| {
        notes().filter(|n| n.body.full_text(words)).select(|n| n.title).to_vec(&db).unwrap()
    };
    assert_eq!(search("quer* AND typed"), [Some("Rust".to_owned())]);
}
