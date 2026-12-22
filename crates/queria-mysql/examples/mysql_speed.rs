//! What a call costs over a real connection, with and without this library:
//! `QUERIA_MYSQL_URL=mysql://root@127.0.0.1/some_database cargo run --release --example mysql_speed`
//!
//! It makes and drops the table `queria_speed`.

use std::time::{Duration, Instant};

use mysql_async::prelude::Queryable;
use queria_mysql::prelude::*;

#[table("queria_speed")]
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
    let url = std::env::var("QUERIA_MYSQL_URL").expect("QUERIA_MYSQL_URL");
    let db = Db::connect(&url)?;
    sql("CREATE TABLE queria_speed (id BIGINT PRIMARY KEY, model VARCHAR(50) NOT NULL)")
        .execute(&db)
        .await?;
    insert!(Speed { id: 1, model: "x" }).run(&db).await?;

    let mut conn = db.pool().get_conn().await.unwrap();
    let text = "SELECT id, model FROM queria_speed WHERE id = ?";
    let one = tokio::sync::Mutex::new(&mut conn);
    time("mysql_async, one connection", || async {
        let _: Option<(i64, String)> = one.lock().await.exec_first(text, (1,)).await.unwrap();
    })
    .await;
    drop(conn);
    // With the defaults of that library.
    let pool = mysql_async::Pool::new(url.as_str());
    time("mysql_async, its pool", || async {
        let mut conn = pool.get_conn().await.unwrap();
        let _: Option<(i64, String)> = conn.exec_first(text, (1,)).await.unwrap();
    })
    .await;
    pool.disconnect().await.unwrap();
    time("queria, by key", || async {
        queria_speed().filter(|s| s.id == 1).first(&db).await.unwrap();
    })
    .await;
    time("queria, by key in db.read", || async {
        let read = db.read(async |tx| queria_speed().filter(|s| s.id == 1).first(&tx).await);
        read.await.unwrap();
    })
    .await;
    sql("DROP TABLE queria_speed").execute(&db).await?;
    db.close().await
}
