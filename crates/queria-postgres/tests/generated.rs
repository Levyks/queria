//! What `queria generate` writes compiles, fits the database and works with links. See
//! `common` for how to run it.

mod common;

use queria_postgres::prelude::*;

#[path = "../../queria-cli/tests/postgres/src/schema.rs"]
mod schema;
use schema::*;

#[derive(Clone, Debug, PartialEq, Eq, SqlType)]
pub struct MeterId(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, SqlEnum)]
#[sql(type = "mood", rename_all = "lowercase")]
pub enum Mood {
    Good,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    pub channels: Vec<u8>,
}

#[tokio::test]
#[queries]
async fn generated_structs_work() {
    let server = common::Server::new("generated").await;
    let db = &server.db;
    assert_eq!(db.migrate(MIGRATIONS).await.unwrap(), 2);
    db.check_schema(TABLES).await.unwrap();

    let in_box = insert!(MeterBox { asset_no: "7", r#type: "wall" }).id(db).await.unwrap();
    let settings = Json(Settings { channels: vec![1, 2] });
    let id = || MeterId("m1".to_owned());
    insert!(Meter { id: id(), box_no: "7", old_box: in_box, settings: settings.clone() })
        .run(db)
        .await
        .unwrap();
    let before = vec![ChangeState::GaveUp];
    insert!(Change { meter_id: id(), before, kind: LabMeter::A, mood: Mood::Good })
        .run(db)
        .await
        .unwrap();
    let found = changes()
        .filter(|c| c.meter().r#box().r#type == "wall" && c.before.has(ChangeState::GaveUp))
        .select(|c| (c.state, c.kind, c.mood, c.meter().old_box().asset_no, c.meter().settings))
        .one(db)
        .await
        .unwrap();
    let expected =
        (ChangeState::Pending, Some(LabMeter::A), Some(Mood::Good), Some("7".into()), settings);
    assert_eq!(found, expected);
    assert_eq!(meter_boxes().select(|b| b.meters_by_old_box().count()).one(db).await.unwrap(), 1);
    assert_eq!(active_meters().one(db).await.unwrap().id, "m1");

    // A table of another schema, with a type that ignores case.
    insert!(LabChange { contact: "Ann@x" }).run(db).await.unwrap();
    let hours = lab_changes().filter(|c| c.contact == "ann@X").select(|c| c.hours).one(db);
    assert_eq!(hours.await.unwrap().unwrap().to_string(), "1.5");
    let day: jiff::civil::Date = "2026-05-01".parse().unwrap();
    readings().insert(db, [&Reading { at: day, value: 1.25 }]).await.unwrap();
    assert_eq!(readings().filter(|r| r.at == day).one(db).await.unwrap().value, 1.25);
    server.end().await;
}
