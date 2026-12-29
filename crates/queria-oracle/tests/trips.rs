//! How often a call waits for the server, which decides its speed on a real network. A proxy
//! delays everything by a fixed time, so a slow computer doesn't change the result. See
//! `common` for how to run it.

mod common;

use std::time::{Duration, Instant};

use common::Server;
use queria_oracle::prelude::*;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

/// There and back.
const TRIP: Duration = Duration::from_millis(200);

#[table("entries", cols = Entries)]
#[derive(Clone, Debug, PartialEq)]
struct Entry {
    #[key]
    id: i64,
    #[belongs_to(Entry, one = above, many = below)]
    parent: Option<i64>,
    name: String,
}

/// Passes everything on after half a trip.
async fn delay(mut from: tokio::net::tcp::OwnedReadHalf, mut to: tokio::net::tcp::OwnedWriteHalf) {
    let (send, mut receive) = tokio::sync::mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    tokio::spawn(async move {
        while let Some((due, bytes)) = receive.recv().await {
            tokio::time::sleep_until(due.into()).await;
            if to.write_all(&bytes).await.is_err() {
                return;
            }
        }
    });
    let mut buffer = vec![0; 1 << 16];
    while let Ok(length @ 1..) = from.read(&mut buffer).await {
        if send.send((Instant::now() + TRIP / 2, buffer[..length].to_vec())).is_err() {
            return;
        }
    }
}

async fn proxy(server: String) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let server = TcpStream::connect(&server).await.unwrap();
            client.set_nodelay(true).unwrap();
            server.set_nodelay(true).unwrap();
            let ((client_read, client_write), (server_read, server_write)) =
                (client.into_split(), server.into_split());
            tokio::spawn(delay(client_read, server_write));
            tokio::spawn(delay(server_read, client_write));
        }
    });
    port
}

/// The trips of the quickest of a few runs, after one that prepares the statements.
async fn trips<T>(call: impl AsyncFn() -> T) -> u128 {
    call().await;
    let mut best = Duration::MAX;
    for _ in 0..4 {
        let start = Instant::now();
        call().await;
        best = best.min(start.elapsed());
    }
    best.as_millis() / TRIP.as_millis()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[queries]
async fn calls_wait_as_little_as_possible() {
    let server = Server::new().await;
    sql("CREATE TABLE entries (id NUMBER(18) PRIMARY KEY, parent NUMBER(18), name VARCHAR2(50) NOT NULL)")
        .execute(&server.db)
        .await
        .unwrap();
    let address = server.url.split('@').nth(1).unwrap().split('/').next().unwrap().to_owned();
    let port = proxy(address.clone()).await;
    let db = &Db::connect(&server.url.replace(&address, &format!("127.0.0.1:{port}"))).unwrap();
    insert!(Entry { id: 1, name: "a" }).run(db).await.unwrap();
    let one = || entries().filter(|r| r.id == 1);
    let table = || entries();

    let mut found = Vec::new();
    let mut note = |name: &'static str, trips: u128| found.push((name, trips));
    note("read", trips(async || one().first(db).await.unwrap()).await);
    // The second is for the commit.
    note("update", trips(async || one().update(db, |r| [r.name.set("b")]).await.unwrap()).await);
    note(
        "update_one",
        trips(async || one().update_one(db, |r| [r.name.set("b")]).await.unwrap()).await,
    );
    note(
        "with_many",
        trips(async || one().with_many(|r| r.below()).to_vec(db).await.unwrap()).await,
    );
    let read = async || db.read(async |tx| one().first(&tx).await).await.unwrap();
    note("db.read with one call", trips(async || read().await).await);
    let nothing = async || db.write(async |tx| one().first(&tx).await).await.unwrap();
    note("db.write that changes nothing", trips(async || nothing().await).await);
    let write = async |tx: WriteTx| {
        one().first(&tx).await?;
        tx.nested(async |tx| one().update(&tx, |r| [r.name.set("c")]).await).await?;
        one().update_one(&tx, |r| [r.name.set("d")]).await
    };
    note("db.write with three calls", trips(async || db.write(&write).await.unwrap()).await);
    let list: Vec<_> =
        (10..1310).map(|id| Entry { id, parent: None, name: id.to_string() }).collect();
    let insert = async || {
        let tx = db.begin().await.unwrap();
        table().insert(&tx, &list).await.unwrap();
        tx.rollback().await.unwrap();
    };
    note("1300 inserts and a rollback", trips(insert).await);
    let upsert = async || {
        let rows = list.iter().take(1000);
        upsert!(Entry { id: r.id, name: &r.name } for r in rows).run(db).await.unwrap();
    };
    note("1000 upserts", trips(upsert).await);
    db.clone().close().await.unwrap();
    server.end().await;

    let expected = [
        ("read", 1),
        ("update", 2),
        ("update_one", 2),
        // One to start with, so that all of it sees the same moment.
        ("with_many", 3),
        ("db.read with one call", 2),
        ("db.write that changes nothing", 1),
        // Two are for savepoints.
        ("db.write with three calls", 6),
        ("1300 inserts and a rollback", 3),
        ("1000 upserts", 2),
    ];
    assert_eq!(found, expected);
}
