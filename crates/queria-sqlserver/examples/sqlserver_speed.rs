//! What a call costs over a real connection, with and without this library:
//! `QUERIA_SQLSERVER_URL=sqlserver://sa:secret@127.0.0.1/some_database?trust_server_certificate=true cargo run --release --example sqlserver_speed`
//!
//! It makes and drops the table `queria_speed`.

use std::time::{Duration, Instant};

use queria_sqlserver::prelude::*;
use queria_sqlserver::tiberius::IntoRow as _;

#[table("queria_speed", cols = Speeds)]
struct Speed {
    #[key]
    id: i64,
    model: String,
}

async fn time(name: &str, mut f: impl AsyncFnMut()) {
    f().await;
    let mut times = Vec::new();
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        let start = Instant::now();
        f().await;
        times.push(start.elapsed());
    }
    times.sort();
    println!("{name:<40} {:>7} us", times[times.len() / 2].as_micros());
}

#[tokio::main]
#[queries]
async fn main() -> Result<()> {
    let url = std::env::var("QUERIA_SQLSERVER_URL").expect("QUERIA_SQLSERVER_URL");
    let db = Db::connect(&url)?;
    sql("CREATE TABLE queria_speed (id BIGINT PRIMARY KEY, model NVARCHAR(100) NOT NULL)")
        .execute(&db)
        .await?;
    speeds().insert(&db, [&Speed { id: 1, model: "x".to_owned() }]).await?;

    let mut client = db.client().await?;
    let text = "SELECT TOP (1) id, model FROM queria_speed WHERE id = @P1";
    time("tiberius, one connection", async || {
        let result = client.query(text, &[&1_i64]).await.expect("it is valid");
        let row = result.into_row().await.expect("it is read").expect("it is there");
        let _: (Option<i64>, Option<&str>) = (row.get(0), row.get(1));
    })
    .await;
    let by_key = || speeds().filter(|s| s.id == 1);
    time("queria, by key", async || {
        by_key().first(&db).await.unwrap();
    })
    .await;
    time("queria, by key in db.read", async || {
        db.read(async |tx| by_key().first(&tx).await).await.unwrap();
    })
    .await;
    time("queria, update_one", async || {
        by_key().update_one(&db, |s| [s.model.set("y")]).await.unwrap();
    })
    .await;
    for count in [10, 1000] {
        let rows: Vec<_> = (2..count + 2).map(|id| Speed { id, model: "z".to_owned() }).collect();
        time(&format!("tiberius, bulk copy of {count} rows"), async || {
            client.simple_query("BEGIN TRANSACTION").await.unwrap();
            let mut copy = client.bulk_insert("queria_speed").await.unwrap();
            for row in &rows {
                copy.send((row.id, row.model.as_str()).into_row()).await.unwrap();
            }
            copy.finalize().await.unwrap();
            client.simple_query("ROLLBACK").await.unwrap();
        })
        .await;
        time(&format!("queria, insert {count} rows"), async || {
            let tx = db.begin().await.unwrap();
            speeds().insert(&tx, &rows).await.unwrap();
            tx.rollback().await.unwrap();
        })
        .await;
        time(&format!("queria, upsert {count} rows"), async || {
            let tx = db.begin().await.unwrap();
            let list = rows.iter().map(|r| (r.id, &r.model));
            upsert!(Speed { id: r.0, model: r.1 } for r in list).run(&tx).await.unwrap();
            tx.rollback().await.unwrap();
        })
        .await;
    }
    drop(client);
    sql("DROP TABLE queria_speed").execute(&db).await?;
    db.close().await
}
