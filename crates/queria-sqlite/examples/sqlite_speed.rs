//! What this library costs on top of SQLite, compared with the same through `rusqlite` with
//! prepared statements: `cargo run --release --example sqlite_speed`

use std::hint::black_box;
use std::time::{Duration, Instant};

use queria_sqlite::prelude::*;
use queria_sqlite::rusqlite::{Connection, params};

const COLUMNS: &str = "id, model, phases, asset_no";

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
fn time(mut f: impl FnMut()) -> f64 {
    let start = Instant::now();
    f();
    let per_round = (2_000_000 / start.elapsed().as_nanos().max(1)).clamp(1, 20_000) as u32;
    let mut best = Duration::MAX;
    let end = Instant::now() + Duration::from_millis(500);
    while Instant::now() < end {
        let start = Instant::now();
        (0..per_round).for_each(|_| f());
        best = best.min(start.elapsed() / per_round);
    }
    best.as_nanos() as f64 / 1000.0
}

fn compare(name: &str, by_hand: impl FnMut(), queria: impl FnMut()) {
    let (by_hand, queria) = (time(by_hand), time(queria));
    println!("{name:<34} {by_hand:>9.2} us {queria:>9.2} us");
}

fn read(connection: &Connection, sql: &str, id: i64) -> Vec<Meter> {
    let mut statement = connection.prepare_cached(sql).unwrap();
    let rows = statement.query_map([id], |row| {
        Ok(Meter {
            id: row.get(0)?,
            model: row.get(1)?,
            phases: row.get(2)?,
            asset_no: row.get(3)?,
        })
    });
    rows.unwrap().map(Result::unwrap).collect()
}

#[queries]
fn main() -> Result<()> {
    let file = std::env::temp_dir().join(format!("queria-speed-{}.sqlite", std::process::id()));
    for (place, db) in [("in memory", Db::in_memory()?), ("in a file", Db::open(&file)?)] {
        println!("{place:<34} {:>12} {:>12}", "rusqlite", "queria");
        measure(&db, place == "in a file", &file)?;
        println!();
    }
    for ending in ["", "-wal", "-shm"] {
        let mut path = file.clone().into_os_string();
        path.push(ending);
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

#[queries]
fn measure(db: &Db, in_file: bool, path: &std::path::Path) -> Result<()> {
    let create = "CREATE TABLE meters (id INTEGER PRIMARY KEY, model TEXT NOT NULL,
                  phases INTEGER NOT NULL, asset_no TEXT)";
    sql(create).execute(db)?;
    let model = |i: i64| format!("model {}", i % 10);
    let rows: Vec<_> = (0..10_000)
        .map(|id| Meter { id, model: model(id), phases: id % 3 + 1, asset_no: None })
        .collect();
    meters().insert(db, &rows)?;
    // The other has its own database, with the same settings.
    let other = path.with_extension("other");
    let connection = if in_file { Connection::open(&other) } else { Connection::open_in_memory() };
    let connection = connection.unwrap();
    connection.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL").unwrap();
    connection.set_prepared_statement_cache_capacity(256);
    connection.execute_batch(create).unwrap();
    let insert = "INSERT INTO meters VALUES (?, ?, ?, ?)";
    let fill = |rows: &[Meter]| {
        connection.execute_batch("BEGIN IMMEDIATE").unwrap();
        for m in rows {
            let mut statement = connection.prepare_cached(insert).unwrap();
            statement.execute(params![m.id, m.model, m.phases, m.asset_no]).unwrap();
        }
        connection.execute_batch("COMMIT").unwrap();
    };
    fill(&rows);

    let by_id = |id: i64| meters().filter(|m| m.id == id);
    let one = format!("SELECT {COLUMNS} FROM meters WHERE id = ? LIMIT 2");
    let all = format!("SELECT {COLUMNS} FROM meters WHERE id < ?");
    compare(
        "one row by key",
        || drop(black_box(read(&connection, &one, 5))),
        || drop(black_box(by_id(5).one(db).unwrap())),
    );
    connection.execute_batch("BEGIN").unwrap();
    db.read(|tx| {
        compare(
            "the same, inside a transaction",
            || drop(black_box(read(&connection, &one, 5))),
            || drop(black_box(by_id(5).one(tx).unwrap())),
        );
        Ok(())
    })?;
    connection.execute_batch("COMMIT").unwrap();
    compare(
        "10 000 rows",
        || drop(black_box(read(&connection, &all, 10_000))),
        || drop(black_box(meters().filter(|m| m.id < 10_000).to_vec(db).unwrap())),
    );
    let (mut a, mut b) = (10_000, 10_000);
    compare(
        "insert one",
        || {
            a += 1;
            let mut statement = connection.prepare_cached(insert).unwrap();
            statement.execute(params![a, "x", 1, None::<String>]).unwrap();
        },
        || {
            b += 1;
            insert!(Meter { id: b, model: "x", phases: 1 }).run(db).unwrap();
        },
    );
    compare(
        "update one",
        || {
            let update = "UPDATE meters SET phases = phases + 1 WHERE id = ?";
            connection.prepare_cached(update).unwrap().execute([5]).unwrap();
        },
        || assert_eq!(by_id(5).update(db, |m| [m.phases.set(m.phases + 1)]).unwrap(), 1),
    );
    let moved = |to: i64| -> Vec<Meter> {
        rows.iter().map(|m| Meter { id: m.id + to, ..m.clone() }).collect()
    };
    let (mut a, mut b) = (1_000_000_000, 1_000_000_000);
    compare(
        "insert 10 000, copying them first",
        || {
            a += 10_000;
            fill(&moved(a));
        },
        || {
            b += 10_000;
            meters().insert(db, &moved(b)).unwrap();
        },
    );
    drop(connection);
    let _ = std::fs::remove_file(other);
    Ok(())
}
