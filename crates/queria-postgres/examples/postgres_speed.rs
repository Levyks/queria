//! What a call costs over a real connection, with and without this library:
//! `QUERIA_POSTGRES_URL=postgres://postgres@127.0.0.1/some_database cargo run --release --example postgres_speed`
//!
//! It makes and drops the table `queria_speed`.

use std::time::{Duration, Instant};

use queria_postgres::prelude::*;

#[table("queria_speed", cols = Speeds)]
struct Speed {
    #[key]
    id: i64,
    model: String,
}

async fn time<F: Future<Output = ()>>(name: &str, f: impl Fn() -> F) {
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
    let url = std::env::var("QUERIA_POSTGRES_URL").expect("QUERIA_POSTGRES_URL");
    let db = Db::connect(&url)?;
    sql("CREATE TABLE queria_speed (id bigint PRIMARY KEY, model text NOT NULL)")
        .execute(&db)
        .await?;
    speeds().insert(&db, [&Speed { id: 1, model: "x".to_owned() }]).await?;

    let client = db.client().await?;
    let text = "SELECT id, model FROM queria_speed WHERE id = $1 LIMIT 1";
    let prepared = client.prepare(text).await.expect("it is valid");
    time("tokio-postgres, prepared, one connection", || async {
        let row = client.query_one(&prepared, &[&1_i64]).await.expect("it is there");
        let _: (i64, String) = (row.get(0), row.get(1));
    })
    .await;
    drop(client);
    let by_key = || speeds().filter(|s| s.id == 1);
    time("queria, by key", || async {
        by_key().first(&db).await.unwrap();
    })
    .await;
    time("queria, by key in db.read", || async {
        db.read(async |tx| by_key().first(&tx).await).await.unwrap();
    })
    .await;
    time("queria, update_one", || async {
        by_key().update_one(&db, |s| [s.model.set("y")]).await.unwrap();
    })
    .await;
    for count in [10, 1000] {
        let rows: Vec<_> = (2..count + 2).map(|id| Speed { id, model: "z".to_owned() }).collect();
        time(&format!("queria, insert {count} rows"), || async {
            let tx = db.begin().await.unwrap();
            speeds().insert(&tx, &rows).await.unwrap();
            tx.rollback().await.unwrap();
        })
        .await;
        time(&format!("queria, upsert {count} rows"), || async {
            let tx = db.begin().await.unwrap();
            let list = rows.iter().map(|r| (r.id, &r.model));
            upsert!(Speed { id: r.0, model: r.1 } for r in list).run(&tx).await.unwrap();
            tx.rollback().await.unwrap();
        })
        .await;
    }
    sql("DROP TABLE queria_speed").execute(&db).await?;
    db.close().await
}
