//! What this library costs on top of the engine, per call:
//! `cargo run --release --example speed`

use std::hint::black_box;
use std::time::{Duration, Instant};

use queria_trixdb::prelude::*;

#[table("meters")]
#[derive(Clone)]
struct Meter {
    #[key]
    id: i64,
    model: String,
    phases: i64,
    asset_no: Option<String>,
}

/// The best of many short rounds, which leaves out what else the computer was doing.
fn time(name: &str, mut f: impl FnMut()) {
    let start = Instant::now();
    f();
    let per_round = (2_000_000 / start.elapsed().as_nanos().max(1)).clamp(1, 20_000) as u32;
    let mut best = Duration::MAX;
    let end = Instant::now() + Duration::from_millis(600);
    while Instant::now() < end {
        let start = Instant::now();
        (0..per_round).for_each(|_| f());
        best = best.min(start.elapsed() / per_round);
    }
    println!("{name:<46} {:>8.2} us", best.as_nanos() as f64 / 1000.0);
}

#[queries]
fn main() -> Result<()> {
    let db = Db::in_memory()?;
    sql("CREATE TABLE meters (id BIGINT PRIMARY KEY, model VARCHAR(50) NOT NULL,
         phases BIGINT NOT NULL, asset_no VARCHAR(50))")
    .execute(&db)?;
    let model = |i: i64| format!("model {}", i % 10);
    let rows: Vec<_> = (0..10_000)
        .map(|id| Meter { id, model: model(id), phases: id % 3 + 1, asset_no: None })
        .collect();
    meters().insert(&db, &rows)?;

    let by_id = |id: i64| meters().filter(|m| m.id == id);
    let search = |id: i64| {
        meters()
            .filter(|m| m.id >= id && m.id < id + 20)
            .filter(|m| m.phases == 3 || m.asset_no.is_not_null())
            .filter(|m| m.model.is_in(["model 1", "model 2", "model 3"]))
            .order_by(|m| m.id)
            .take(10)
    };
    let text = by_id(1).to_sql()?.sql;
    let long = search(1).to_sql()?;
    println!("{text}\n{}\n", long.sql);

    time("build the SQL, by key", || drop(black_box(by_id(5).to_sql())));
    time("build the SQL, longer query", || drop(black_box(search(5).to_sql())));
    let mut session = db.session()?;
    let prepared = session.prepare(&text).unwrap();
    let five = [trixdb::Value::Int64(5)];
    time("engine alone, by key, prepared", || {
        let outcome = session.execute_prepared(&prepared, &five).unwrap().outcome;
        let trixdb::Outcome::Rows(mut rows) = outcome else { panic!() };
        black_box(rows.next_row().unwrap());
    });
    time("engine alone, by key, SQL text", || {
        let outcome = session.execute(&text, &five).unwrap().outcome;
        let trixdb::Outcome::Rows(mut rows) = outcome else { panic!() };
        black_box(rows.next_row().unwrap());
    });
    time("queria, by key", || drop(black_box(by_id(5).one(&db).unwrap())));
    db.read(|tx| {
        time("queria, by key, inside a transaction", || {
            drop(black_box(by_id(5).one(tx).unwrap()));
        });
        Ok(())
    })?;
    time("queria, longer query", || drop(black_box(search(5).to_vec(&db).unwrap())));
    let mut next = 10_000;
    time("queria, insert", || {
        next += 1;
        insert!(Meter { id: next, model: "x", phases: 1 }).run(&db).unwrap();
    });
    time("queria, update by key", || {
        by_id(5).update_one(&db, |m| [m.phases.set(m.phases + 1)]).unwrap();
    });
    time("queria, 10 000 rows", || {
        drop(black_box(meters().filter(|m| m.id < 10_000).to_vec(&db).unwrap()))
    });
    Ok(())
}
