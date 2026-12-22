//! What `queria generate` writes compiles, and works with links.

use queria_mysql::prelude::*;

#[path = "../../queria-cli/tests/project/src/schema.rs"]
mod schema;
use schema::{changes, meter_boxes, meters};

#[derive(Clone, Debug, PartialEq, Eq, SqlType)]
pub struct MeterId(pub String);

#[test]
#[queries]
fn links_have_sensible_names() {
    let sql = changes()
        .filter(|c| c.meter().r#box().r#type == "wall")
        .select(|c| (c.meter_id, c.state, c.meter().old_box().asset_no))
        .to_sql()
        .unwrap()
        .sql;
    assert_eq!(sql.matches("LEFT JOIN").count(), 3, "{sql}");
    let sql = meter_boxes().select(|b| b.meters_by_old_box().count()).to_sql().unwrap().sql;
    assert!(sql.contains("`old_box`"), "{sql}");
    assert_eq!(schema::TABLES.len(), 4);
    assert_eq!(schema::MIGRATIONS.len(), 2);
    let _ = meters();
}
