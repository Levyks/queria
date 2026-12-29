//! What `queria generate` writes compiles, fits the database and works with links. See
//! `common` for how to run it.

mod common;

use queria_oracle::prelude::*;

#[path = "../../queria-cli/tests/oracle_11g/src/schema.rs"]
mod old_schema;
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
    assert_eq!(server.migrate(MIGRATIONS).await, 2);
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

/// Keys from a sequence and a trigger, which 11g needs and later versions still have.
#[tokio::test]
#[queries]
async fn keys_from_triggers() {
    use old_schema::{Change, MIGRATIONS, Rack, TABLES, changes, racks};

    let server = common::Server::new().await;
    let db = &server.db;
    assert_eq!(db.migrate(MIGRATIONS).await.unwrap(), 1);
    if server.version().await >= 12 {
        // From then on, the column has to say that it is JSON.
        assert!(db.check_schema(TABLES).await.unwrap_err().to_string().contains("isn't Json"));
        let check = "ALTER TABLE changes ADD CHECK (settings IS JSON)";
        sql(check).execute(db).await.unwrap();
    }
    db.check_schema(TABLES).await.unwrap();
    assert_eq!(insert!(Rack { asset_no: "a" }).id(db).await.unwrap(), 1);
    assert_eq!(insert!(Rack { id: 7, asset_no: "b" }).id(db).await.unwrap(), 7);
    let settings = serde_json::json!({ "level": 1 });
    let change = insert!(Change { rack_id: 7, code: "new", settings: &settings });
    let made = change.returning(|c| (c.seq, c.code, c.settings)).one(db).await.unwrap();
    assert_eq!(made, (1, "NEW".to_owned(), settings));
    let numbers = insert!(Rack { asset_no: n } for n in ["c", "d"]).returning(|s| s.id);
    assert_eq!(numbers.to_vec(db).await.unwrap(), [2, 3]);
    assert_eq!(racks().count(db).await.unwrap(), 4);
    assert_eq!(changes().one(db).await.unwrap().rack_id, 7);
    server.end().await;
}
