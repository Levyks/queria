//! Tests with answers of real servers, in `tests/recorded`. To record them again:
//! `RECORD=23 QUERIA_ORACLE_URL=... cargo test -p oracle-rs-queria record -- --ignored`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

use crate::buffer::Input;
use crate::capabilities::Capabilities;
use crate::error::{Error, Result};
use crate::handshake;
use crate::lob::Operation;
use crate::reply::{Asked, Reply};
use crate::value::{ColumnInfo, OracleType, Row, Value};
use crate::wire::Response;
use crate::{Config, Connection, crypto, oson};

const VERSIONS: [&str; 2] = ["21", "23"];

fn folder() -> PathBuf {
    [env!("CARGO_MANIFEST_DIR"), "tests", "recorded"].iter().collect()
}

fn recorded(version: &str, name: &str) -> &'static [u8] {
    static ALL: LazyLock<HashMap<String, Vec<u8>>> = LazyLock::new(|| {
        let files = std::fs::read_dir(folder()).expect("the answers are there");
        let files = files.map(|file| {
            let path = file.unwrap().path();
            let name = path.file_stem().unwrap().to_string_lossy().into_owned();
            (name, std::fs::read(path).unwrap())
        });
        files.collect()
    });
    let name = format!("{version}-{name}");
    ALL.get(&name).unwrap_or_else(|| panic!("{name} wasn't recorded"))
}

/// Passes packets on, and keeps what is in those of the server: an entry for each answer.
async fn proxy(server: String, answers: Arc<Mutex<Vec<Vec<u8>>>>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (client, _) = listener.accept().await.unwrap();
        let server = TcpStream::connect(server).await.unwrap();
        let ((mut from_client, mut to_client), (mut from_server, mut to_server)) =
            (client.into_split(), server.into_split());
        let log = Arc::clone(&answers);
        tokio::spawn(async move {
            let mut buffer = vec![0; 1 << 16];
            while let Ok(length @ 1..) = from_client.read(&mut buffer).await {
                log.lock().unwrap().push(Vec::new());
                to_server.write_all(&buffer[..length]).await.unwrap();
            }
        });
        let (mut long, mut header) = (false, [0; 8]);
        while from_server.read_exact(&mut header).await.is_ok() {
            let [a, b, c, d, kind, ..] = header;
            let length = u32::from_be_bytes(if long { [a, b, c, d] } else { [0, 0, a, b] });
            let mut payload = vec![0; length as usize - 8];
            from_server.read_exact(&mut payload).await.unwrap();
            if kind == 6 {
                let mut answers = answers.lock().unwrap();
                answers.last_mut().unwrap().extend_from_slice(&payload[2..]);
            }
            long |= kind == 2;
            let _ = to_client.write_all(&[&header[..], &payload].concat()).await;
        }
    });
    port
}

const TABLE: &str = "CREATE TABLE queria_recorded (id NUMBER, text VARCHAR2(4000), c CLOB, b BLOB,
                     j JSON, l LONG) TABLESPACE users";
const ROWS: &str = "SELECT LEVEL, RPAD('x', MOD(LEVEL, 7) * 5, 'é€😀'), NULL AS nothing,
    MOD(LEVEL, 3) AS often, DATE '2026-01-02', TIMESTAMP '2026-01-02 03:04:05.5 -03:30' AS at,
    CAST(LEVEL / 4 AS BINARY_DOUBLE), HEXTORAW('00ff'), ROWID, INTERVAL '1 02:03:04.5' DAY TO SECOND,
    N'né', CASE WHEN LEVEL > 107 THEN RPAD('y', 700, 'y') END AS longer
    FROM dual CONNECT BY LEVEL <= 110";
const LOBS: &str = "SELECT id, c, b, j, c AS again FROM queria_recorded ORDER BY id";
const LONG: &str = "SELECT id, l, text FROM queria_recorded ORDER BY id";
const RETURNED: &str =
    "UPDATE queria_recorded SET id = id + 1 RETURNING id, text, HEXTORAW('00ff'),
                        CAST(id AS BINARY_DOUBLE), DATE '2026-01-02' INTO :1, :2, :3, :4, :5";
const RETURNED_LOBS: &str = "UPDATE queria_recorded SET id = id RETURNING c, b INTO :1, :2";
const FILLED: &str =
    "BEGIN :1 := RPAD('é', 900, 'x'); :2 := 7; :3 := NULL; :4 := NULL; :5 := TRUE; END;";

fn out(ty: OracleType) -> Value {
    Value::Out(ty, 32_767)
}
fn returned() -> Vec<Value> {
    use OracleType::*;
    [Number, Varchar, Raw, BinaryDouble, Date].map(out).to_vec()
}
fn returned_lobs() -> Vec<Value> {
    [OracleType::Clob, OracleType::Blob].map(out).to_vec()
}
fn filled() -> Vec<Value> {
    use OracleType::*;
    [Varchar, Number, Varchar, Boolean, Boolean].map(out).to_vec()
}

#[tokio::test]
#[ignore = "changes the recorded answers"]
async fn record() {
    let version = std::env::var("RECORD").expect("RECORD");
    let url = std::env::var("QUERIA_ORACLE_URL").expect("QUERIA_ORACLE_URL");
    let (login, address) = url.trim_start_matches("oracle://").split_once('@').unwrap();
    let (user, password) = login.split_once(':').unwrap();
    let (server, service) = address.split_once('/').unwrap();
    let answers = Arc::new(Mutex::new(Vec::new()));
    let port = proxy(server.to_owned(), Arc::clone(&answers)).await;
    let config = Config::new("127.0.0.1", port, service, user, password).inline_lobs(true);
    let connection = Connection::connect_with_config(config).await.unwrap();
    std::fs::create_dir_all(folder()).unwrap();
    let save = |names: &[&str]| {
        let answers: Vec<_> = answers.lock().unwrap().drain(..).collect();
        let answers = answers.into_iter().filter(|answer| !answer.is_empty());
        for (name, answer) in names.iter().zip(answers) {
            if !name.is_empty() {
                std::fs::write(folder().join(format!("{version}-{name}.bin")), answer).unwrap();
            }
        }
    };
    // What follows is about logging in, and has secrets.
    save(&["protocol", "types"]);

    let result = connection.query(ROWS, &[]).await.unwrap();
    connection.fetch_more(&result, 100).await.unwrap();
    save(&["rows", "more"]);
    let _ = connection.execute("DROP TABLE queria_recorded PURGE", &[]).await;
    connection.execute(TABLE, &[]).await.unwrap();
    for id in 0..4_usize {
        let text = |length: usize| Value::from("aé€😀".repeat(length * id));
        let values = [
            (id as i64).into(),
            text(20),
            text(25),
            vec![7; 100 * id].into(),
            format!("{{\"a\":[1.5,-2,true,null,\"{}\"],\"b\":{{\"c\":\"d\"}}}}", "é".repeat(id))
                .into(),
            text(30),
        ];
        let insert = "INSERT INTO queria_recorded VALUES (:1, :2, :3, :4, :5, :6)";
        connection.execute(insert, &values).await.unwrap();
    }
    save(&[]);
    connection.query(LOBS, &[]).await.unwrap();
    save(&["described", "lobs"]);
    let result = connection.query(LONG, &[]).await.unwrap();
    connection.fetch_more(&result, 100).await.unwrap();
    save(&["long-described", "long"]);
    connection.execute(RETURNED, &returned()).await.unwrap();
    save(&["returned"]);
    connection.execute(RETURNED_LOBS, &returned_lobs()).await.unwrap();
    save(&["returned-lobs", "read"]);
    connection.execute(FILLED, &filled()).await.unwrap();
    save(&["filled"]);
    let lob = connection.create_lob(&"x".into()).await.unwrap();
    save(&["create"]);
    connection.free_lob(lob).await.unwrap();
    assert!(connection.query("SELECT * FROM nowhere", &[]).await.is_err());
    // After a marker of each side.
    let error: Vec<_> = answers.lock().unwrap().drain(..).filter(|a| !a.is_empty()).collect();
    std::fs::write(folder().join(format!("{version}-error.bin")), error.last().unwrap()).unwrap();
    connection.execute("DROP TABLE queria_recorded PURGE", &[]).await.unwrap();
    connection.close().await.unwrap();
}

fn caps(version: &str) -> Capabilities {
    handshake::protocol(&mut Input::new(recorded(version, "protocol").to_vec())).unwrap()
}

/// Reads an answer that arrives in these pieces.
fn read(mut reply: Reply, pieces: &[&[u8]]) -> Result<Reply> {
    let mut input = Input::default();
    for (i, piece) in pieces.iter().enumerate() {
        input.extend(piece);
        match reply.read(&mut input) {
            Err(Error::Incomplete) if i + 1 < pieces.len() => input.back(),
            Err(e) => return Err(e),
            Ok(()) if i + 1 < pieces.len() || input.left() > 0 => {
                return Err(Error::Protocol("bytes after the end".to_owned()));
            }
            Ok(()) => return Ok(reply),
        }
    }
    Err(Error::Incomplete)
}

fn places(values: &[Value]) -> Vec<ColumnInfo> {
    let place = |(i, value): (usize, &Value)| {
        crate::connection::place(i, value.declared().expect("it has a type"))
    };
    values.iter().enumerate().map(place).collect()
}

struct Case {
    name: String,
    data: &'static [u8],
    start: Box<dyn Fn() -> Reply>,
}

/// Every kind of answer, and how the reading of it starts.
fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for version in VERSIONS {
        let caps = caps(version);
        let mut add = |name: &str, start: Box<dyn Fn() -> Reply>| {
            let data = recorded(version, name);
            cases.push(Case { name: format!("{version}-{name}"), data, start });
        };
        let rows = move || Reply::new(caps, Asked::Rows { most: 100 }, [].into());
        let first = read(rows(), &[recorded(version, "rows")]).unwrap();
        let (columns, before) = (first.columns, first.rows.last().cloned());
        add("rows", Box::new(rows));
        add(
            "more",
            Box::new(move || {
                let asked = Asked::Rows { most: 100 };
                let mut reply = Reply::new(caps, asked, Arc::clone(&columns));
                reply.before.clone_from(&before);
                reply
            }),
        );
        add("described", Box::new(rows));
        let columns_of = |name| read(rows(), &[recorded(version, name)]).unwrap().columns;
        let columns = columns_of("long-described");
        add(
            "long",
            Box::new(move || Reply::new(caps, Asked::Rows { most: 100 }, Arc::clone(&columns))),
        );
        let columns = crate::connection::defined(&columns_of("described"), true);
        add(
            "lobs",
            Box::new(move || Reply::new(caps, Asked::Rows { most: 100 }, Arc::clone(&columns))),
        );
        let answer =
            move |asked: fn() -> Asked| Box::new(move || Reply::new(caps, asked(), [].into()));
        add("returned", answer(|| Asked::Returned(places(&returned()))));
        add("returned-lobs", answer(|| Asked::Returned(places(&returned_lobs()))));
        add(
            "filled",
            answer(|| Asked::Filled {
                places: places(&filled()),
                filled: (1..6).map(|n| (n, true)).collect(),
            }),
        );
        let read = Operation::Read { offset: 1, amount: 1 };
        let locator = locator(version);
        add(
            "read",
            Box::new(move || Reply::new(caps, Asked::Lob { operation: read, locator }, [].into())),
        );
        add(
            "create",
            answer(|| {
                let operation = Operation::CreateTemporary(OracleType::Clob);
                Asked::Lob { operation, locator: 40 }
            }),
        );
        add("error", answer(|| Asked::Nothing));
    }
    cases
}

/// How long the locator of the first LOB is that was read.
fn locator(version: &str) -> usize {
    let asked = Asked::Returned(places(&returned_lobs()));
    let reply = Reply::new(caps(version), asked, [].into());
    let reply = read(reply, &[recorded(version, "returned-lobs")]).unwrap();
    let lobs = reply.outputs.iter().flatten();
    lobs.filter_map(|v| if let Value::Lob(lob) = v { Some(lob.locator.len()) } else { None })
        .next()
        .unwrap()
}

fn shown(reply: &Reply) -> String {
    let rows: Vec<_> = reply.rows.iter().map(Row::values).collect();
    let Reply { columns, outputs, lob_data, locator, end, .. } = reply;
    format!("{columns:?} {rows:?} {outputs:?} {lob_data:?} {locator:?} {end:?}")
}

#[test]
fn packets_end_anywhere() {
    for Case { name, data, start } in cases() {
        let whole = read(start(), &[data]).unwrap_or_else(|e| panic!("{name}: {e}"));
        let expected = shown(&whole);
        assert!(data.len() < 20_000, "{name} has {} bytes", data.len());
        let last = data.len() - 1;
        for at in 1..data.len() {
            let (a, b) = data.split_at(at);
            let reply = read(start(), &[a, b]);
            let reply = reply.unwrap_or_else(|e| panic!("{name} at {at} of {last}: {e}"));
            assert!(shown(&reply) == expected, "{name} at {at} of {last}");
        }
        for size in [1, 2, 3, 7] {
            let pieces: Vec<_> = data.chunks(size).collect();
            let reply = read(start(), &pieces).unwrap_or_else(|e| panic!("{name} by {size}: {e}"));
            assert!(shown(&reply) == expected, "{name} by {size}");
        }
    }
}

#[test]
fn what_was_recorded() {
    for version in VERSIONS {
        let find = |name: &str| {
            let name = format!("{version}-{name}");
            let case = cases().into_iter().find(|case| case.name == name).unwrap();
            read((case.start)(), &[case.data]).unwrap()
        };
        let (first, more) = (find("rows"), find("more"));
        assert_eq!((first.rows.len(), more.rows.len()), (100, 10));
        assert_eq!(more.rows[9][0].as_i64(), Some(110));
        assert_eq!(more.rows[9][11].as_str().map(str::len), Some(700));
        let lobs = find("lobs");
        assert_eq!(lobs.rows[3][1].as_str(), Some(&*"aé€😀".repeat(75)));
        let json = r#"{"a":[1.5,-2,true,null,"é"],"b":{"c":"d"}}"#;
        assert_eq!(lobs.rows[1][3].as_str(), Some(json));
        assert_eq!(find("long").rows[2][1].as_str(), Some(&*"aé€😀".repeat(60)));
        let returned = find("returned");
        assert_eq!(returned.outputs[1][3].as_str(), Some(&*"aé€😀".repeat(60)));
        assert!(returned.outputs[1][0].is_null());
        let filled = find("filled");
        assert!(filled.outputs[2][0].is_null() && filled.outputs[3][0].is_null());
        assert!(matches!(filled.outputs[4][0], Value::Boolean(true)));
        assert_eq!(find("error").end.error.unwrap().code, 942);
    }
}

/// Numbers that are the same each time.
struct Random(u64);

impl Random {
    fn next(&mut self, most: usize) -> usize {
        // SplitMix64.
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % most.max(1) as u64) as usize
    }

    fn bytes(&mut self, most: usize) -> Vec<u8> {
        (0..self.next(most)).map(|_| self.next(256) as u8).collect()
    }

    /// Something close to an answer: with other bytes, cut off, or with parts twice.
    fn change(&mut self, data: &[u8]) -> Vec<u8> {
        /// What lengths and counts look like when they are meant to hurt.
        const LARGE: [&[u8]; 6] = [
            &[8, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
            &[0x88, 0x80, 0, 0, 0, 0, 0, 0, 0],
            &[4, 0xff, 0xff, 0xff, 0xff],
            &[254, 4, 0x7f, 0xff, 0xff, 0xff],
            &[0xff, 0xff, 0xff, 0xff],
            &[0, 0, 0, 0],
        ];
        let mut data = data.to_vec();
        for _ in 0..=self.next(4) {
            let at = self.next(data.len());
            let end = (at + self.next(40)).min(data.len());
            match self.next(5) {
                0 if at < data.len() => data[at] = self.next(256) as u8,
                1 => data.truncate(at),
                2 => {
                    let part = data[at..end].to_vec();
                    data.splice(at..at, part);
                }
                3 => {
                    let large = LARGE[self.next(LARGE.len())];
                    let end = (at + large.len()).min(data.len());
                    data.splice(at..end, large.iter().copied());
                }
                _ => {
                    let part = self.bytes(20);
                    data.splice(at..end, part);
                }
            }
        }
        data
    }
}

/// Whatever a server sends, the program goes on, and soon.
#[test]
fn hostile_answers() {
    let mut random = Random(7);
    let cases = cases();
    for _ in 0..15_000 {
        let case = &cases[random.next(cases.len())];
        let data = random.change(case.data);
        let (a, b) = data.split_at(random.next(data.len()));
        if let Ok(reply) = read((case.start)(), &[a, b]) {
            assert!(reply.rows.len() <= 100, "{}", case.name);
        }
        let _ = read((case.start)(), &[&random.bytes(200)]);
    }
}

#[test]
fn hostile_logins() {
    let mut random = Random(8);
    for _ in 0..5000 {
        let version = VERSIONS[random.next(2)];
        for (name, reads) in [
            ("protocol", (|input| handshake::protocol(input).map(drop)) as fn(&mut Input) -> _),
            ("types", handshake::data_types),
            ("types", |input| handshake::accepted(input).map(drop)),
            ("types", |input| handshake::refused(input).map(drop)),
        ] {
            // The table of types is long, and the same all the way.
            let mut data = recorded(version, name).to_vec();
            data.truncate(300);
            let _ = reads(&mut Input::new(random.change(&data)));
        }
        let caps = caps(version);
        let mut pairs = vec![8, 1, 2];
        for (name, value) in [("AUTH_SESSKEY", "00FF"), ("AUTH_VFR_DATA", "AB")] {
            let mut pair = crate::buffer::Output::default();
            pair.pair(name, value, 0x4815);
            pairs.extend(pair.0);
        }
        let _ = read(Reply::new(caps, Asked::LogIn, [].into()), &[&random.change(&pairs)]);
        let mut hex = |most| crypto::hex(&random.bytes(most));
        let challenge = crypto::Challenge {
            session_key: hex(80),
            verifier: hex(40),
            salt: hex(20),
            verifier_type: 0x1b25,
            password_iterations: 4096,
            key_iterations: 3,
        };
        let _ = crypto::Answer::new(&challenge, b"tiger");
    }
}

#[test]
fn hostile_json() {
    let mut random = Random(9);
    // A list, an object with three members, numbers, texts, a date and bytes.
    let mut good = vec![0xff, b'J', b'Z', 1, 0, 0, 3, 0, 6, 0, 60, 0, 0, 1, 2, 3];
    good.extend([0, 0, 0, 2, 0, 4, 1, b'a', 1, b'b', 1, b'c']);
    good.extend([0x84, 3, 1, 2, 3, 0, 11, 0, 20, 0, 24, 0xc0, 3, 0, 28, 0, 28, 0, 31]);
    good.extend([0x33, 2, 0xc3, 0xa9, 0x34, 2, 193, 6, 0x30, 0x31, 0x36, 0xbf, 0xf8]);
    good.extend([0; 6]);
    good.extend([0x3c, 120, 126, 1, 2, 3, 4, 5, 0x7e, 2, 1, 2]);
    for _ in 0..50_000 {
        let data = random.change(&good);
        match oson::to_text(&data) {
            Ok(text) => assert!(text.len() <= data.len() * 256, "{data:?}"),
            Err(Error::Incomplete) => panic!("it would wait: {data:?}"),
            Err(_) => {}
        }
        assert!(!matches!(oson::to_text(&random.bytes(60)), Err(Error::Incomplete)));
    }
}
