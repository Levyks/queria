//! What a call costs over a real connection, with and without this library:
//! `QUERIA_ORACLE_URL=oracle://me:secret@127.0.0.1/FREEPDB1 cargo run --release --example oracle_speed`
//!
//! It makes and drops the table `queria_speed`.

use std::time::{Duration, Instant};

use queria_oracle::oracle_thin::Value as OracleValue;
use queria_oracle::prelude::*;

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
    let url = std::env::var("QUERIA_ORACLE_URL").expect("QUERIA_ORACLE_URL");
    let db = Db::connect(&url)?;
    sql("CREATE TABLE queria_speed (id NUMBER(18) PRIMARY KEY, model VARCHAR2(50) NOT NULL)")
        .execute(&db)
        .await?;
    speeds().insert(&db, [&Speed { id: 1, model: "x".to_owned() }]).await?;

    let client = db.client().await?;
    let text = "SELECT id, model FROM queria_speed WHERE id = :1 FETCH NEXT 1 ROWS ONLY";
    time("oracle-thin, one connection", || async {
        let result = client.execute(text, &[1_i64.into()]).await.expect("it is there");
        let row = result.rows.into_iter().next().expect("it is there").into_values();
        let _: (Option<i64>, String) = match &row[..] {
            [id, OracleValue::String(model)] => (id.as_i64(), model.clone()),
            _ => unreachable!("the columns have other types"),
        };
    })
    .await;
    let rows: Vec<_> = (2..1002_i64).map(|id| vec![id.into(), "z".into()]).collect();
    time("oracle-thin, insert 1000 rows", || async {
        let text = "INSERT INTO queria_speed (id, model) VALUES (:1, :2)";
        client.execute_batch(text, &rows).await.expect("it works");
        client.rollback().await.expect("it works");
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
