//! What `queria generate` writes compiles, fits the database and works with links. See
//! `common` for how to run it.

mod common;

use queria_sqlserver::prelude::*;

#[path = "../../queria-cli/tests/sqlserver/src/schema.rs"]
mod schema;
use schema::*;

#[derive(Clone, Debug, PartialEq, Eq, SqlType)]
pub struct MeterId(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, SqlEnum)]
#[sql(rename_all = "lowercase")]
pub enum State {
    Pending,
    Sent,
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
    let price = rust_decimal::Decimal::new(125_000, 4);
    insert!(Meter { id: id(), box_no: "7", old_box: in_box, settings: settings.clone(), price })
        .run(db)
        .await
        .unwrap();
    let seq = insert!(Change { meter_id: id(), hours: 36.0 }).id(db).await.unwrap();
    insert!(MeterTag { meter_id: id(), tag } for tag in ["new", "old"]).run(db).await.unwrap();
    let found = changes()
        .filter(|c| c.meter().r#box().r#type == "wall" && c.meter().price == price)
        .select(|c| (c.state, c.days, c.meter().old_box().asset_no, c.meter().settings))
        .one(db)
        .await
        .unwrap();
    assert_eq!(found, (State::Pending, 1.5, Some("7".into()), settings));
    assert_eq!(meter_boxes().select(|b| b.meters_by_old_box().count()).one(db).await.unwrap(), 1);
    let active = active_meters().one(db).await.unwrap();
    assert_eq!((active.id.as_str(), active.changes), ("m1", Some(1)));
    let tags = meters().with_many(|m| m.meter_tags().order_by(|t| t.tag));
    assert_eq!(tags.one(db).await.unwrap().1.len(), 2);

    // The version tells whether somebody changed a row since it was read.
    let read = changes().filter(|c| c.seq == seq).one(db).await.unwrap();
    let mine = || changes().filter(|c| c.seq == seq && c.version == &read.version);
    let new = mine().returning(|c| c.version).update(db, |c| set!(c { state: State::Sent }));
    assert_ne!(new.await.unwrap()[0], read.version);
    assert!(!mine().update_one(db, |c| set!(c { hours: 0.0 })).await.unwrap());

    // A table of another schema, and one whose past the server keeps.
    let made = insert!(LabChange {}).id(db).await.unwrap();
    assert_eq!(lab_changes().one(db).await.unwrap().id, made);
    insert!(Price { code: "eur", amount: price }).run(db).await.unwrap();
    prices().everything().update(db, |p| [p.amount.set(p.amount * price)]).await.unwrap();
    let now = prices().one(db).await.unwrap();
    assert_eq!(now.amount.to_string(), "156.25");
    assert_eq!(now.valid_to.year(), 9999);
    server.end().await;
}
