//! What `queria generate` writes compiles, fits the database and works with links. See
//! `common` for how to run it.

mod common;

use queria_oracle::prelude::*;

#[path = "../../queria-cli/tests/oracle/src/schema.rs"]
mod schema;
use schema::*;

#[derive(Clone, Debug, PartialEq, Eq, SqlType)]
pub struct MeterId(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, SqlEnum)]
#[sql(rename_all = "lowercase")]
pub enum ChangeState {
    Pending,
    #[sql("gave up")]
    GaveUp,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    pub channels: Vec<u8>,
}

#[tokio::test]
#[queries]
async fn generated_structs_work() {
    let server = common::Server::new().await;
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
    insert!(Change { meter_id: id() }).run(db).await.unwrap();
    changes()
        .filter(|c| c.meter().r#box().r#type == "wall" && c.state == ChangeState::Pending)
        .update_one(db, |c| [c.state.set(ChangeState::GaveUp)])
        .await
        .unwrap();
    let found = changes()
        .select(|c| (c.state, c.meter().old_box().asset_no, c.meter().settings))
        .one(db)
        .await
        .unwrap();
    assert_eq!(found, (ChangeState::GaveUp, Some("7".into()), settings));
    assert_eq!(meter_boxes().select(|b| b.meters_by_old_box().count()).one(db).await.unwrap(), 1);
    assert_eq!(active_meters().one(db).await.unwrap().id, "m1");
    // The trigger filled it in.
    assert!(meters().one(db).await.unwrap().seen.is_some());

    // Names that were written in quotes.
    let at: jiff::civil::DateTime = "2026-05-01T10:00:00".parse().unwrap();
    let lower: rust_decimal::Decimal = "1.25".parse().unwrap();
    insert!(Reading { at, lower }).run(db).await.unwrap();
    let doubled =
        readings().filter(|r| r.lower == lower).select(|r| r.doubled).one(db).await.unwrap();
    assert_eq!(doubled, Some("2.5".parse().unwrap()));
    insert!(ExactRow { id: 3 }).run(db).await.unwrap();
    assert_eq!(exact().one(db).await.unwrap(), ExactRow { id: 3 });
    server.end().await;
}
