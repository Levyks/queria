//! What SQL Server has and other databases don't, and values at their limits. See `common` for
//! how to run them.

mod common;

use common::{Server, uses};
use jiff::civil::{Date, DateTime, Time};
use queria_sqlserver::prelude::*;
use queria_sqlserver::{Error, ErrorKind, Migration, Value};
use rust_decimal::Decimal;
use serde_json::json;

const TYPES: &[Migration] = &[Migration {
    name: "V1__types.sql",
    sql: "
        CREATE SCHEMA lab;
        GO
        CREATE TYPE lab.Code FROM VARCHAR(20) NOT NULL;
        GO
        CREATE TABLE samples (
            id UNIQUEIDENTIFIER PRIMARY KEY DEFAULT NEWSEQUENTIALID(),
            flag BIT, tiny TINYINT, small SMALLINT, whole INT, big BIGINT,
            cost DECIMAL(38, 10), price MONEY, change SMALLMONEY, ratio REAL, exact FLOAT,
            code lab.Code, fixed CHAR(5), name NVARCHAR(50), old VARCHAR(50), body NVARCHAR(MAX),
            meta NVARCHAR(MAX) NOT NULL DEFAULT '{}' CHECK (ISJSON(meta) = 1),
            raw VARBINARY(MAX), short_raw VARBINARY(20),
            day DATE, clock TIME, moment DATETIME2, at DATETIMEOFFSET, legacy DATETIME,
            minute SMALLDATETIME, doc XML,
            doubled AS whole * 2, version ROWVERSION
        );",
}];

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Meta {
    #[serde(default)]
    level: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, SqlType)]
struct Code(String);

#[table("samples")]
#[derive(Clone, Debug, PartialEq)]
struct Sample {
    #[key]
    #[default]
    id: uuid::Uuid,
    flag: Option<bool>,
    tiny: Option<u8>,
    small: Option<i16>,
    whole: Option<i32>,
    big: Option<i64>,
    cost: Option<Decimal>,
    price: Option<Decimal>,
    change: Option<Decimal>,
    ratio: Option<f32>,
    exact: Option<f64>,
    code: Code,
    fixed: Option<String>,
    name: Option<String>,
    old: Option<String>,
    body: Option<String>,
    #[default]
    meta: Json<Meta>,
    raw: Option<Vec<u8>>,
    short_raw: Option<Vec<u8>>,
    day: Option<Date>,
    clock: Option<Time>,
    moment: Option<DateTime>,
    at: Option<jiff::Timestamp>,
    legacy: Option<DateTime>,
    minute: Option<DateTime>,
    doc: Option<String>,
    #[generated]
    doubled: Option<i64>,
    #[generated]
    version: Vec<u8>,
}

fn some<T: std::str::FromStr>(text: &str) -> Option<T>
where
    T::Err: std::fmt::Debug,
{
    Some(text.parse().unwrap())
}

fn sample(id: u128) -> Sample {
    Sample {
        id: uuid::Uuid::from_u128(id),
        flag: Some(true),
        tiny: Some(255),
        small: Some(i16::MIN),
        whole: Some(-7),
        big: Some(i64::MIN),
        cost: some("-1234567890123456789.0123456789"),
        price: some("-0.0001"),
        change: some("214748.3647"),
        ratio: Some(0.1),
        exact: Some(-1.797_693_134_862_315_7e308),
        code: Code("a-1".into()),
        fixed: Some("ab   ".into()),
        name: Some("ação 😀 'x' [%_]\\ ".into()),
        old: Some("plain \"text\"\t\u{1}".into()),
        body: Some("é".repeat(9000)),
        meta: Json(Meta { level: 3, note: Some("it's \"ok\"".into()) }),
        raw: Some((0..=255).cycle().take(20_000).collect()),
        short_raw: Some(vec![0, 255, 10, 0]),
        day: some("0001-01-01"),
        clock: some("23:59:59.999999"),
        moment: some("9999-12-31T23:59:59.999999"),
        at: some("1969-12-31T23:59:59.000001Z"),
        legacy: some("1899-12-31T10:00:00.5"),
        minute: some("2079-06-06T23:59:00"),
        doc: Some("<a>1</a>".into()),
        doubled: Some(-14),
        version: Vec::new(),
    }
}

#[tokio::test]
#[queries]
async fn types() {
    let server = Server::new("types").await;
    let db = &server.db;
    db.migrate(TYPES).await.unwrap();
    db.check_schema(&[Sample::TABLE]).await.unwrap();
    let by_id = |id: u128| samples().filter(move |s| s.id == uuid::Uuid::from_u128(id));
    let read = async |id: u128| {
        let mut row = by_id(id).one(db).await.unwrap();
        assert_eq!(row.version.len(), 8);
        row.version.clear();
        row
    };
    let empty = |id: u128| Sample {
        id: uuid::Uuid::from_u128(id),
        code: Code(String::new()),
        flag: None,
        tiny: None,
        small: None,
        whole: None,
        big: None,
        cost: None,
        price: None,
        change: None,
        ratio: None,
        exact: None,
        fixed: None,
        name: None,
        old: None,
        body: None,
        meta: Json(Meta::default()),
        raw: None,
        short_raw: None,
        day: None,
        clock: None,
        moment: None,
        at: None,
        legacy: None,
        minute: None,
        doc: None,
        doubled: None,
        version: Vec::new(),
    };
    // One row has a parameter for each value, and several rows are one parameter.
    samples().insert(db, [&sample(1)]).await.unwrap();
    samples().insert(db, [&sample(2), &empty(3)]).await.unwrap();
    samples().insert(db, [&empty(4)]).await.unwrap();
    for (id, expected) in [(1, sample(1)), (2, sample(2)), (3, empty(3)), (4, empty(4))] {
        assert_eq!(read(id).await, expected);
    }

    // Every value finds its row again.
    let one = sample(1);
    let found = async |query: Query<Samples>| query.count(db).await.unwrap();
    assert_eq!(found(samples().filter(|s| s.flag == true)).await, 2);
    assert_eq!(found(samples().filter(|s| s.tiny == 255 && s.small == i16::MIN)).await, 2);
    assert_eq!(
        found(samples().filter(|s| s.big == i64::MIN && s.cost == one.cost.as_ref().unwrap()))
            .await,
        2
    );
    assert_eq!(
        found(
            samples().filter(|s| s.price == one.price.as_ref().unwrap()
                && s.change == one.change.as_ref().unwrap())
        )
        .await,
        2
    );
    assert_eq!(
        found(samples().filter(|s| s.ratio == 0.1_f32 && s.exact == one.exact.as_ref().unwrap()))
            .await,
        2
    );
    assert_eq!(found(samples().filter(|s| s.code == Code("a-1".into()))).await, 2);
    assert_eq!(
        found(
            samples().filter(
                |s| s.name == one.name.as_ref().unwrap() && s.old == one.old.as_ref().unwrap()
            )
        )
        .await,
        2
    );
    assert_eq!(
        found(
            samples().filter(
                |s| s.body == one.body.as_ref().unwrap() && s.raw == one.raw.as_ref().unwrap()
            )
        )
        .await,
        2
    );
    assert_eq!(
        found(samples().filter(|s| s.short_raw == one.short_raw.as_ref().unwrap())).await,
        2
    );
    assert_eq!(
        found(samples().filter(
            |s| s.day == one.day.as_ref().unwrap() && s.clock == one.clock.as_ref().unwrap()
        ))
        .await,
        2
    );
    assert_eq!(
        found(samples().filter(
            |s| s.moment == one.moment.as_ref().unwrap() && s.at == one.at.as_ref().unwrap()
        ))
        .await,
        2
    );
    assert_eq!(found(samples().filter(|s| s.legacy == one.legacy.as_ref().unwrap())).await, 2);
    assert_eq!(found(samples().filter(|s| s.minute == one.minute.as_ref().unwrap())).await, 2);
    let version = by_id(1).select(|s| s.version).one(db).await.unwrap();
    assert_eq!(found(samples().filter(|s| s.version == &version)).await, 1);

    // The server makes a key, and a list has values of every kind.
    let id = insert!(Sample { code: Code("made".into()) }).id(db).await.unwrap();
    assert_eq!(samples().filter(|s| s.id == id).one(db).await.unwrap().code.0, "made");
    let days: Vec<Date> = (1..100).map(|i| Date::constant(1900 + i, 1, 1)).collect();
    let with = |day: Date| days.iter().copied().chain([day]).collect::<Vec<_>>();
    assert_eq!(found(samples().filter(|s| s.day.is_in(with(one.day.unwrap())))).await, 2);
    let costs = (0..99).map(|i| Decimal::new(i, 3)).chain(one.cost).collect::<Vec<_>>();
    assert_eq!(found(samples().filter(|s| s.cost.is_in(&costs))).await, 2);
    let raws = (0..99).map(|i| vec![i]).chain(one.short_raw.clone()).collect::<Vec<_>>();
    assert_eq!(found(samples().filter(|s| s.short_raw.is_in(&raws))).await, 2);
    let ids = (1..=100).map(uuid::Uuid::from_u128).collect::<Vec<_>>();
    assert_eq!(found(samples().filter(|s| s.id.is_in(&ids))).await, 4);

    // NULL goes into every type.
    let nothing = by_id(1).update(db, |s| {
        set!(s {
            flag: None,
            tiny: None,
            small: None,
            whole: None,
            big: None,
            cost: None,
            price: None,
            change: None,
            ratio: None,
            exact: None,
            fixed: None,
            name: None,
            old: None,
            body: None,
            raw: None,
            short_raw: None,
            day: None,
            clock: None,
            moment: None,
            at: None,
            legacy: None,
            minute: None,
            doc: None,
        })
    });
    nothing.await.unwrap();
    let left = Sample { code: one.code.clone(), meta: one.meta.clone(), ..empty(1) };
    assert_eq!(read(1).await, left);
    server.end().await;
}

/// Values that a type can't hold are errors, not other values.
#[tokio::test]
async fn values_that_dont_fit() {
    let server = Server::new("limits").await;
    let db = &server.db;
    db.migrate(TYPES).await.unwrap();
    let message =
        async |text: &str| sql(text).one::<Option<Text>>(db).await.unwrap_err().to_string();
    assert!(
        message("SELECT CAST(922337203685477.5807 AS MONEY) AS m").await.contains("DECIMAL(19, 4)")
    );
    assert!(message("SELECT NCHAR(0xD83D) AS half").await.contains("UTF-16"));
    assert_eq!(sql("SELECT 1").one::<i64>(db).await.unwrap(), 1);
    for (text, expected) in [
        ("CAST(-899999999999.9999 AS MONEY)", "-899999999999.9999"),
        ("CAST('99999999999999999999999999999999999999' AS DECIMAL(38, 0))", &"9".repeat(38)[..]),
        (
            "CAST('-0.00000000000000000000000000000000000001' AS DECIMAL(38, 38))",
            "-0.00000000000000000000000000000000000001",
        ),
        ("CAST(0 AS DECIMAL(5, 2))", "0.00"),
    ] {
        let read: Text = sql(format!("SELECT {text}")).one(db).await.unwrap();
        assert_eq!(read.0, expected);
        let same = format!("SELECT CASE WHEN {text} = @P1 THEN 1 ELSE 0 END");
        assert_eq!(sql(same).bind(read).one::<i64>(db).await.unwrap(), 1, "{text}");
    }
    let refused = async |query: queria_sqlserver::Selected<i64>| {
        query.to_vec(db).await.unwrap_err().to_string()
    };
    let nan = samples().filter(|s| s.exact.eq(f64::NAN)).select(|s| s.big.coalesce(0));
    assert!(refused(nan).await.contains("has no NaN"));
    let large = sql("SELECT @P1").bind(u64::MAX).one::<i64>(db).await.unwrap_err();
    assert!(large.to_string().contains("no numbers as large as 18446744073709551615"));
    let early = samples().filter(|s| s.day.eq(Date::constant(-1, 1, 1)));
    assert!(refused(early.select(|s| s.big.coalesce(0))).await.contains("years 1 to 9999"));
    let long = insert!(Sample { code: Code("x".repeat(21)) }).run(db).await.unwrap_err();
    assert!(long.to_string().contains("would be truncated"), "{long}");
    let wrong = "UPDATE samples SET meta = 'no JSON'";
    insert!(Sample { code: Code("a".into()) }).run(db).await.unwrap();
    let wrong = sql(wrong).execute(db).await.unwrap_err();
    assert!(
        matches!(wrong.kind(), Some(ErrorKind::Check(c)) if c.table.as_deref() == Some("samples"))
    );
    let null = sql("UPDATE samples SET code = NULL").execute(db).await.unwrap_err();
    assert!(
        matches!(null.kind(), Some(ErrorKind::NotNull(_))) && null.violates("code"),
        "{null:?}"
    );
    server.end().await;
}

/// A number as the database wrote it.
#[derive(Debug)]
struct Text(String);
impl queria_sqlserver::SqlType for Text {
    type Base = Self;
    type Null = Option<Self>;
    type Map<U: queria_sqlserver::SqlType<Base = U>> = U;
    type Carry<U: queria_sqlserver::SqlType> = U;
    const KIND: queria_sqlserver::Kind = queria_sqlserver::Kind::Decimal;
    fn to_value(&self) -> Value {
        Value::Decimal(self.0.clone())
    }
    fn from_value(value: Value) -> std::result::Result<Self, queria_sqlserver::Mismatch> {
        match value {
            Value::Decimal(text) => Ok(Text(text)),
            other => Err(queria_sqlserver::Mismatch::new("decimal", &other)),
        }
    }
}

#[table("numbers")]
#[derive(Clone, Debug, PartialEq)]
struct Number {
    #[key]
    id: i64,
    whole: Option<i64>,
    float: Option<f64>,
    exact: Option<Decimal>,
    text: Option<String>,
    code: Option<String>,
    day: Option<Date>,
    moment: Option<DateTime>,
    at: Option<jiff::Timestamp>,
}

const NUMBERS: &[Migration] = &[Migration {
    name: "V1__numbers.sql",
    sql: "CREATE TABLE numbers (id INT PRIMARY KEY, whole INT, float FLOAT, exact DECIMAL(12, 3),
              text NVARCHAR(100), code VARCHAR(100), day DATE, moment DATETIME2, at DATETIMEOFFSET);
          INSERT INTO numbers (id) VALUES (1);
          INSERT INTO numbers VALUES (2, -7, -7.5, -7.256, N'  Ação 😀  ', 'ab  ', '1968-02-29',
              '1969-12-31T23:59:59.75', '1970-01-01T01:30:00.25+03:00');",
}];

#[queria_sqlserver::test(NUMBERS)]
#[queries]
async fn functions_at_the_edges(db: Db) {
    let db = &db;
    let one = |id: i64| numbers().filter(|n| n.id == id);
    macro_rules! both {
        ($f:expr, $null:expr, $value:expr) => {
            assert_eq!(one(1).select($f).one(db).await.unwrap(), $null);
            assert_eq!(one(2).select($f).one(db).await.unwrap(), $value);
        };
    }
    fn date(text: &str) -> Option<Date> {
        some(text)
    }
    fn at(text: &str) -> Option<DateTime> {
        some(text)
    }
    fn stamp(text: &str) -> Option<jiff::Timestamp> {
        some(text)
    }
    fn number(text: &str) -> Option<Decimal> {
        some(text)
    }

    both!(
        |n| (n.whole.abs(), n.float.abs(), n.exact.abs()),
        (None, None, None),
        (Some(7), Some(7.5), number("7.256"))
    );
    both!(
        |n| (n.whole.floor(), n.float.floor(), n.exact.floor()),
        (None, None, None),
        (Some(-7), Some(-8.0), number("-8"))
    );
    both!(
        |n| (n.whole.ceil(), n.float.ceil(), n.exact.ceil()),
        (None, None, None),
        (Some(-7), Some(-7.0), number("-7"))
    );
    both!(|n| (n.float.round(0), n.exact.round(2)), (None, None), (Some(-8.0), number("-7.260")));
    both!(
        |n| (n.whole.divide(2), n.exact.divide(Decimal::TWO), n.float.divide(0.0)),
        (None, None, None),
        (Some(-3.5), Some(-3.628), None)
    );
    both!(
        |n| (n.whole.remainder(4), n.whole.remainder(0), n.float.remainder(2.0)),
        (None, None, None),
        (Some(-3), None, Some(-1.5))
    );
    both!(|n| n.exact.remainder(Decimal::TWO), None, number("-1.256"));
    both!(
        |n| (n.whole.to_text(), n.float.to_text(), n.exact.to_text()),
        (None, None, None),
        (some("-7"), some("-7.5"), some("-7.256"))
    );
    both!(
        |n| (n.whole.to_float(), n.whole.to_text().to_integer()),
        (None, None),
        (Some(-7.0), Some(-7))
    );
    // Two emoji halves are one character, and the spaces at the end count.
    both!(
        |n| (n.text.char_count(), n.code.char_count(), n.text.trim().char_count()),
        (None, None, None),
        (Some(10), Some(4), Some(6))
    );
    both!(
        |n| (n.text.trim(), n.text.to_uppercase()),
        (None, None),
        (some("Ação 😀"), some("  AÇÃO 😀  "))
    );
    both!(
        |n| (n.text.trim_start(), n.text.trim_end()),
        (None, None),
        (some("Ação 😀  "), some("  Ação 😀"))
    );
    both!(
        |n| (n.text.substring(3, 3), n.text.replace("ç", "[%]")),
        (None, None),
        (some("ção"), some("  A[%]ão 😀  "))
    );
    both!(
        |n| (n.text.concat("!"), n.code.concat("ç")),
        (None, None),
        (some("  Ação 😀  !"), some("ab  ç"))
    );
    both!(
        |n| (n.code.ends_with("b"), n.code.ends_with("b  "), n.text.ends_with(" ")),
        (false, false, false),
        (false, true, true)
    );
    both!(
        |n| (n.code.contains(""), n.code.starts_with(""), n.code.ends_with("")),
        (false, false, false),
        (true, true, true)
    );
    both!(
        |n| (n.whole.coalesce(5_000_000_000), n.text.coalesce("ç"), n.code.coalesce("ç")),
        (5_000_000_000, "ç".to_owned(), "ç".to_owned()),
        (-7, "  Ação 😀  ".to_owned(), "ab  ".to_owned())
    );
    both!(
        |n| (n.whole.is_distinct_from(-7), !n.whole.is_distinct_from(-7)),
        (true, false),
        (false, true)
    );
    both!(
        |n| (n.whole.is_distinct_from(None), n.whole.is_distinct_from(n.whole)),
        (false, false),
        (true, false)
    );

    both!(
        |n| (n.day.year(), n.day.month(), n.day.day(), n.day.hour()),
        (None, None, None, None),
        (Some(1968), Some(2), Some(29), Some(0))
    );
    both!(
        |n| (n.moment.hour(), n.moment.minute(), n.moment.second()),
        (None, None, None),
        (Some(23), Some(59), Some(59))
    );
    // Whatever the offset was, everything is in UTC.
    both!(
        |n| (n.at, n.at.year(), n.at.month(), n.at.day()),
        (None, None, None, None),
        (stamp("1969-12-31T22:30:00.25Z"), Some(1969), Some(12), Some(31))
    );
    both!(
        |n| (n.at.hour(), n.at.minute(), n.at.second()),
        (None, None, None),
        (Some(22), Some(30), Some(0))
    );
    both!(
        |n| (n.day.start_of_day(), n.day.start_of_month(), n.day.start_of_year()),
        (None, None, None),
        (date("1968-02-29"), date("1968-02-01"), date("1968-01-01"))
    );
    both!(
        |n| (n.moment.start_of_day(), n.moment.start_of_month(), n.moment.start_of_year()),
        (None, None, None),
        (at("1969-12-31T00:00:00"), at("1969-12-01T00:00:00"), at("1969-01-01T00:00:00"))
    );
    both!(
        |n| (n.at.start_of_day(), n.at.start_of_month(), n.at.start_of_year()),
        (None, None, None),
        (
            stamp("1969-12-31T00:00:00Z"),
            stamp("1969-12-01T00:00:00Z"),
            stamp("1969-01-01T00:00:00Z")
        )
    );
    both!(
        |n| (n.day.add_months(12), n.day.add_days(-60), n.day.add_seconds(-1)),
        (None, None, None),
        (date("1969-02-28"), date("1967-12-31"), date("1968-02-28"))
    );
    both!(
        |n| (n.moment.add_months(2), n.moment.add_days(1), n.moment.add_seconds(-5_000_000_000)),
        (None, None, None),
        (at("1970-02-28T23:59:59.75"), at("1970-01-01T23:59:59.75"), at("1811-07-23T15:06:39.75"))
    );
    both!(
        |n| (n.at.add_months(2), n.at.add_days(1), n.at.add_seconds(90)),
        (None, None, None),
        (
            stamp("1970-02-28T22:30:00.25Z"),
            stamp("1970-01-01T22:30:00.25Z"),
            stamp("1969-12-31T22:31:30.25Z")
        )
    );
    let (day, moment) = (date("1970-01-01").unwrap(), at("1970-01-01T00:00:01.5").unwrap());
    both!(
        |n| (n.day.seconds_since(day), n.moment.seconds_since(moment)),
        (None, None),
        (Some(-58_060_800), Some(-1))
    );
    let stamps = stamp("1969-12-31T22:29:58.5Z").unwrap();
    both!(|n| n.at.seconds_since(stamps), None, Some(1));

    let totals = numbers().totals().select(|t| {
        (
            t.sum(|n| n.whole),
            t.avg(|n| n.whole),
            t.max(|n| n.whole.is_null()),
            t.count_distinct(|n| n.day),
        )
    });
    assert_eq!(totals.one(db).await.unwrap(), (Some(-7), Some(-7.0), Some(true), 1));
    insert!(Number { id, whole: i64::from(i32::MAX) } for id in 10..14).run(db).await.unwrap();
    let sum = numbers().filter(|n| n.id >= 10).sum(db, |n| n.whole).await.unwrap();
    assert_eq!(sum, Some(4 * i64::from(i32::MAX)), "the sum needs more room than a value");
    let long = "ab%[_".repeat(3000);
    one(1).update(db, |n| [n.text.set("x")]).await.unwrap();
    let joined = one(1).select(|n| n.text.concat(&long).replace("%", "").char_count());
    assert_eq!(joined.one(db).await.unwrap(), Some(12_001));
}

/// Text follows the collation of its column, except where it says exactly.
#[queria_sqlserver::test]
#[queries]
async fn text_and_collations(db: Db) {
    #[table("words")]
    #[derive(Clone, Debug, PartialEq)]
    struct Word {
        #[key]
        id: i64,
        text: String,
        strict: String,
        utf: String,
        greek: String,
    }
    let db = &db;
    let create = "CREATE TABLE words (id INT PRIMARY KEY, text NVARCHAR(50) NOT NULL,
        strict NVARCHAR(50) COLLATE Latin1_General_100_BIN2 NOT NULL,
        utf VARCHAR(50) COLLATE Latin1_General_100_CI_AS_SC_UTF8 NOT NULL,
        greek VARCHAR(50) COLLATE Greek_CI_AS NOT NULL)";
    sql(create).execute(db).await.unwrap();
    let list = ["Straße", "a[b]c", "100%", "x_y", "it's", "Ω 😀", "end "];
    let greek = |text: &str| if text.starts_with('Ω') { "Ω".to_owned() } else { "a".to_owned() };
    let numbered = || list.iter().enumerate();
    insert!(Word { id: i as i64, text: *t, strict: *t, utf: *t, greek: greek(t) } for (i, t) in numbered())
        .run(db)
        .await
        .unwrap();
    for (i, text) in numbered() {
        let row = words().filter(|w| w.id == i as i64).one(db).await.unwrap();
        assert_eq!((&row.text[..], &row.strict[..], &row.utf[..]), (*text, *text, *text));
        assert_eq!(row.greek, greek(text));
        let part: String = text.chars().skip(1).take(3).collect();
        for exact in [false, true] {
            let ids = async |found: Query<Words>| {
                found.order_by(|w| w.id).select(|w| w.id).to_vec(db).await.unwrap()
            };
            let upper = if exact { part.clone() } else { part.to_uppercase() };
            let contains = if exact {
                ids(words().filter(|w| w.strict.contains(&part) && w.utf.contains_exact(&part)))
                    .await
            } else {
                ids(words().filter(|w| w.text.contains(&upper) && w.utf.contains(&upper))).await
            };
            assert_eq!(contains, [i as i64], "{part}");
            let from: String = text.chars().take(3).collect();
            let starts = words().filter(|w| w.text.starts_with(&from) && w.utf.starts_with(&from));
            assert_eq!(ids(starts).await, [i as i64], "{from}");
            let end: String = text.chars().skip(1).collect();
            let ends = words().filter(|w| w.text.ends_with(&end) && w.utf.ends_with(&end));
            assert_eq!(ids(ends).await, [i as i64], "{end}");
        }
    }
    let count = async |found: Query<Words>| found.count(db).await.unwrap();
    assert_eq!(count(words().filter(|w| w.text == "END")).await, 1);
    assert_eq!(count(words().filter(|w| w.strict == "END")).await, 0);
    assert_eq!(count(words().filter(|w| w.text.eq_exact("end"))).await, 0);
    assert_eq!(count(words().filter(|w| w.utf.eq_exact("end "))).await, 1);
    assert_eq!(count(words().filter(|w| w.greek == "Ω")).await, 1);
    assert_eq!(count(words().filter(|w| w.greek.is_in(["ω", "b"]))).await, 1);
    // The collation of the server takes every emoji for nothing. The one that the page names
    // doesn't, and still ignores the case.
    let same = |collation: &str| {
        format!(
            "SELECT IIF(@P1 = @P2 {collation}, 1, 0), IIF(@P1 = '' {collation}, 1, 0), \
             IIF(CONCAT('a', @P1) = CONCAT('A', @P1) {collation}, 1, 0)"
        )
    };
    let emoji = async |collation: &str| {
        let found = sql(same(collation)).bind("😀").bind("🚀");
        found.one::<(i64, i64, i64)>(db).await.unwrap()
    };
    assert_eq!(emoji("COLLATE SQL_Latin1_General_CP1_CI_AS").await, (1, 1, 1));
    assert_eq!(emoji("COLLATE Latin1_General_100_CI_AS_SC").await, (0, 0, 1));
}

/// The type of a parameter decides whether the server can use an index.
#[queria_sqlserver::test]
#[queries]
async fn indexes_are_used(db: Db) {
    #[table("parts")]
    #[derive(Clone, Debug, PartialEq)]
    struct Part {
        #[key]
        id: i64,
        code: String,
        name: String,
        other: Option<i64>,
        filler: String,
    }
    let db = &Db::with_config(config(&db).await, 1);
    let create = "CREATE TABLE parts (id INT PRIMARY KEY, code VARCHAR(20) NOT NULL,
            name NVARCHAR(20) NOT NULL, other INT, filler CHAR(200) NOT NULL,
            INDEX codes (code), INDEX names (name), INDEX others (other));
        INSERT INTO parts SELECT n, CONCAT('C', n), CONCAT('N', n), NULLIF(n, 7), '' FROM
            (SELECT TOP (20000) ROW_NUMBER() OVER (ORDER BY a.object_id) AS n
             FROM sys.all_columns a CROSS JOIN sys.all_columns b) x";
    sql(create).execute(db).await.unwrap();
    sql("CREATE TYPE none AS TABLE (a INT)").execute(db).await.unwrap();
    let mut slow = Vec::new();
    let mut check = async |name: &str, query: Selected<i64>, rows: usize| {
        let (scans, seeks) = uses(db, "parts").await;
        assert_eq!(query.to_vec(db).await.unwrap().len(), rows, "{name}");
        let (more_scans, more_seeks) = uses(db, "parts").await;
        if more_scans > scans || more_seeks == seeks {
            slow.push(name.to_owned());
        }
    };
    let ids = |found: Query<Parts>| found.select(|p| p.id);
    check("key", ids(parts().filter(|p| p.id == 5)), 1).await;
    check("varchar", ids(parts().filter(|p| p.code == "C500")), 1).await;
    check("nvarchar", ids(parts().filter(|p| p.name == "N500")), 1).await;
    check("exactly", ids(parts().filter(|p| p.code.eq_exact("C500"))), 1).await;
    check("start", ids(parts().filter(|p| p.code.starts_with("C1999"))), 11).await;
    check("short list", ids(parts().filter(|p| p.code.is_in(["C1", "C2"]))), 2).await;
    let many: Vec<_> = (0..70).map(|i| format!("C{i}")).collect();
    check("long list", ids(parts().filter(|p| p.code.is_in(&many))), 69).await;
    check("null", ids(parts().filter(|p| !p.other.is_distinct_from(None))), 1).await;
    check("null or value", ids(parts().filter(|p| !p.other.is_distinct_from(9))), 1).await;
    assert!(slow.is_empty(), "these read a whole index: {slow:?}");
}

async fn config(db: &Db) -> queria_sqlserver::Config {
    use queria_sqlserver::tiberius::AuthMethod;
    let url = std::env::var("QUERIA_SQLSERVER_URL").unwrap();
    let (user, address) = url["sqlserver://".len()..].rsplit_once('@').unwrap();
    let (user, password) = user.split_once(':').unwrap();
    let (host, port) = address.split(['/', '?']).next().unwrap().split_once(':').unwrap();
    let mut config = queria_sqlserver::Config::new();
    config.host(host);
    config.port(port.parse().unwrap());
    config.database(sql("SELECT DB_NAME()").one::<String>(db).await.unwrap());
    config.authentication(AuthMethod::sql_server(user, password));
    config.trust_cert();
    config
}

const JOBS: &[Migration] = &[Migration {
    name: "V1__jobs.sql",
    sql: "
        CREATE TABLE owners (id BIGINT IDENTITY PRIMARY KEY, name NVARCHAR(50) NOT NULL UNIQUE);
        CREATE TABLE jobs (
            id BIGINT IDENTITY PRIMARY KEY,
            owner_id BIGINT REFERENCES owners(id),
            code VARCHAR(20) NOT NULL,
            region VARCHAR(20) NOT NULL,
            runs INT NOT NULL DEFAULT 0,
            price DECIMAL(9, 3),
            body NVARCHAR(MAX),
            made DATETIMEOFFSET NOT NULL DEFAULT SYSDATETIMEOFFSET(),
            CONSTRAINT jobs_code UNIQUE (code, region)
        );",
}];

#[table("owners")]
#[derive(Clone, Debug, PartialEq)]
struct Owner {
    #[key]
    #[generated]
    id: i64,
    name: String,
}

#[table("jobs")]
#[derive(Clone, Debug, PartialEq)]
struct Job {
    #[key]
    #[generated]
    id: i64,
    #[belongs_to(Owner)]
    owner_id: Option<i64>,
    code: String,
    region: String,
    #[default]
    runs: i64,
    price: Option<Decimal>,
    body: Option<String>,
    #[default]
    made: jiff::Timestamp,
}

#[tokio::test]
#[queries]
async fn returning_and_upserts() {
    let server = Server::new("returning").await;
    let db = &server.db;
    db.migrate(JOBS).await.unwrap();
    db.check_schema(&[Owner::TABLE, Job::TABLE]).await.unwrap();
    let ann = insert!(Owner { name: "ann" }).id(db).await.unwrap();
    // The same with triggers, which count rows of their own and change the last identity.
    for triggers in [false, true] {
        if triggers {
            let make = |event: &str| {
                format!(
                    "CREATE TRIGGER on_{event} ON jobs AFTER {event} AS BEGIN
                    INSERT INTO owners (name) SELECT NEWID() FROM (VALUES (1), (2), (3)) x(a);
                 END"
                )
            };
            for event in ["INSERT", "UPDATE", "DELETE"] {
                sql(make(event)).execute(db).await.unwrap();
            }
        }
        jobs().everything().delete(db).await.unwrap();
        let list: Vec<String> = (0..5).map(|i| format!("c{i}")).collect();
        let long = "ç".repeat(5000);
        let made = insert!(Job { owner_id: ann, code, region: "eu", price: Decimal::new(1500, 3), body: &long }
            for code in &list);
        let made =
            made.returning(|j| row! { j.id, j.code, j.price, j.made, size: j.body.char_count() });
        let made = made.to_vec(db).await.unwrap();
        assert_eq!(
            made.iter().map(|j| &j.code).collect::<Vec<_>>(),
            list.iter().collect::<Vec<_>>()
        );
        for job in &made {
            let real = jobs().filter(|j| j.id == job.id).one(db).await.unwrap();
            assert_eq!((&real.code, real.made), (&job.code, job.made));
            assert_eq!((job.price.unwrap().to_string().as_str(), job.size), ("1.500", Some(5000)));
        }
        let id = insert!(Job { code: "one", region: "eu" }).id(db).await.unwrap();
        assert_eq!(jobs().filter(|j| j.id == id).one(db).await.unwrap().code, "one");
        let again = insert!(Job { code, region: "eu" } for code in ["c4", "c5"]).or_ignore();
        assert_eq!(again.clone().returning(|j| j.code).to_vec(db).await.unwrap(), ["c5"]);
        assert_eq!(again.run(db).await.unwrap(), 0);
        assert_eq!(
            insert!(Job { code, region: "eu" } for code in ["d1", "d2"]).run(db).await.unwrap(),
            2
        );

        // Whole rows, as a queue does it.
        let claimed = jobs()
            .filter(|j| j.runs == 0)
            .order_by(|j| j.code)
            .take(2)
            .returning(|j| j)
            .update(db, |j| [j.runs.set(j.runs + 1)])
            .await
            .unwrap();
        let mut codes: Vec<_> = claimed.iter().map(|j| (j.code.as_str(), j.runs)).collect();
        codes.sort_unstable();
        assert_eq!(codes, [("c0", 1), ("c1", 1)]);
        assert_eq!(claimed[0].body.as_deref(), Some(&long[..]));
        assert!(
            jobs().filter(|j| j.code == "c2").update_one(db, |j| [j.runs.set(5)]).await.unwrap()
        );
        let gone = jobs().filter(|j| j.runs == 1).returning(|j| j.id).delete(db).await.unwrap();
        assert_eq!(gone.len(), 2);
        let nothing = jobs().filter(|j| j.runs == 1).returning(|j| j.id).delete(db).await.unwrap();
        assert!(nothing.is_empty());
        let rest = jobs().order_by(|j| j.code).skip(1).take(2).delete(db).await.unwrap();
        assert_eq!(rest, 2);
        let link = insert!(Job { code: "l", region: "eu" }).returning(|j| j.owner().name).one(db);
        assert!(link.await.unwrap_err().to_string().contains("no links"));

        let upsert = |code: &'static str, runs: i64| upsert!(Job { code, region: "eu", runs, owner_id: ann } keep owner_id);
        upsert("c9", 1).on(|j| (j.code, j.region)).run(db).await.unwrap();
        upsert("c9", 7).on(|j| (j.code, j.region)).run(db).await.unwrap();
        assert_eq!(jobs().filter(|j| j.code == "c9").select(|j| j.runs).one(db).await.unwrap(), 7);
        // The key is generated, so it can't tell whether a row exists.
        let error = upsert("c9", 8).run(db).await.unwrap_err().to_string();
        assert!(error.contains(".on(|t| t.column)"), "{error}");
        let error = insert!(Job { code: "c9", region: "eu" }).run(db).await.unwrap_err();
        assert!(error.is_unique_violation() && error.violates("jobs_code"), "{error:?}");
    }
    server.end().await;
}

/// A trigger that writes in its own way can't tell the new key.
#[queria_sqlserver::test(JOBS)]
#[queries]
async fn triggers_instead_of_a_write(db: Db) {
    let db = &db;
    let trigger = "CREATE TRIGGER own ON owners INSTEAD OF INSERT AS
                   INSERT INTO owners (name) SELECT UPPER(name) FROM inserted";
    sql(trigger).execute(db).await.unwrap();
    for _ in 0..2 {
        let error = insert!(Owner { name: "ann" }).id(db).await.unwrap_err().to_string();
        assert!(error.contains("`owners` has an INSTEAD OF trigger"), "{error}");
    }
    assert_eq!(insert!(Owner { name: "bob" }).run(db).await.unwrap(), 1);
    let gone = owners().everything().returning(|o| o.name).delete(db).await.unwrap();
    assert_eq!(gone, ["BOB"]);
}

/// Keys of several columns, rows of nothing but defaults, and which column `id` returns.
#[queria_sqlserver::test]
#[queries]
async fn defaults_and_long_keys(db: Db) {
    #[table("lab.seats")]
    #[derive(Clone, Debug, PartialEq)]
    struct Seat {
        #[key]
        #[default]
        tenant: String,
        #[key]
        #[generated]
        number: i64,
        #[default]
        note: String,
    }
    let db = &db;
    sql("CREATE SCHEMA lab").execute(db).await.unwrap();
    let create = "CREATE TABLE lab.seats (tenant VARCHAR(5) DEFAULT 'eu', number BIGINT IDENTITY,
                  note VARCHAR(9) NOT NULL DEFAULT 'new', PRIMARY KEY (tenant, number))";
    sql(create).execute(db).await.unwrap();
    db.check_schema(&[Seat::TABLE]).await.unwrap();
    assert_eq!(insert!(Seat {}).id(db).await.unwrap(), 1);
    assert_eq!(insert!(Seat {} for _ in 0..3).run(db).await.unwrap(), 3);
    let made = insert!(Seat {}).returning(|s| (s.tenant, s.number)).one(db).await.unwrap();
    assert_eq!(made, ("eu".to_owned(), 5));
    insert!(Seat { tenant: "us" } for _ in 0..3).run(db).await.unwrap();
    // Some rows of a table whose key is two columns.
    let last = lab_seats().order_by(|s| (s.tenant.desc(), s.number.desc()));
    assert_eq!(
        last.clone().skip(1).take(3).update(db, |s| set!(s { note: "x" })).await.unwrap(),
        3
    );
    let changed = lab_seats().filter(|s| s.note == "x").order_by(|s| s.number).select(|s| s.number);
    assert_eq!(changed.to_vec(db).await.unwrap(), [5, 6, 7]);
    assert_eq!(last.take(0).delete(db).await.unwrap(), 0);
    assert_eq!(lab_seats().everything().take(5).delete(db).await.unwrap(), 5);
    assert_eq!(lab_seats().count(db).await.unwrap(), 3);
}

/// Slices, and what the server refuses about an order.
#[queria_sqlserver::test(NUMBERS)]
#[queries]
async fn slices_and_orders(db: Db) {
    let db = &db;
    insert!(Number { id, whole: id / 2, text: "x" } for id in 3..=10).run(db).await.unwrap();
    let ids = async |query: Query<Numbers>| query.select(|n| n.id).to_vec(db).await.unwrap();
    let sorted = || numbers().order_by(|n| n.id);
    assert_eq!(ids(sorted().take(2)).await, [1, 2]);
    assert!(ids(sorted().take(0)).await.is_empty());
    assert!(ids(sorted().skip(3).take(0)).await.is_empty());
    assert_eq!(ids(sorted().skip(8)).await, [9, 10]);
    assert_eq!(ids(numbers().skip(8)).await.len(), 2);
    assert!(ids(sorted().take(u64::MAX).skip(100)).await.is_empty());
    let whole = || numbers().select(|n| n.whole).distinct();
    assert_eq!(whole().count(db).await.unwrap(), 7);
    assert_eq!(whole().skip(2).take(3).to_vec(db).await.unwrap().len(), 3);
    assert_eq!(whole().take(3).to_vec(db).await.unwrap().len(), 3);
    assert_eq!(sorted().skip(2).take(5).count(db).await.unwrap(), 5);
    assert!(sorted().skip(9).exists(db).await.unwrap());
    assert!(!sorted().skip(10).exists(db).await.unwrap());
    // An order in a subquery, with and without a slice.
    let of = |query: Query<Numbers>| numbers().filter(|n| n.id.is_in(query.select(|m| m.id)));
    assert_eq!(ids(of(sorted()).order_by(|n| n.id)).await.len(), 10);
    assert_eq!(ids(of(sorted().take(3)).order_by(|n| n.id)).await, [1, 2, 3]);
    assert_eq!(ids(of(sorted().skip(8)).order_by(|n| n.id)).await, [9, 10]);
    let nulls = numbers().order_by(|n| (n.whole.asc().nulls_last(), n.id)).take(2);
    assert_eq!(ids(nulls).await, [2, 3]);
    let nulls = numbers().order_by(|n| (n.whole.desc().nulls_first(), n.id)).take(2);
    assert_eq!(ids(nulls).await, [1, 10]);
    // More values than a statement has room for.
    let most: Vec<i64> = (5..20_000).collect();
    assert_eq!(numbers().filter(|n| n.id.is_in(&most)).count(db).await.unwrap(), 6);
    assert_eq!(numbers().filter(|n| !n.id.is_in(&most)).count(db).await.unwrap(), 4);
    let list: Vec<Option<i64>> = (100..200).map(Some).collect();
    let none = numbers().filter(|n| n.whole.is_in(list.iter().flatten().copied()));
    assert_eq!(none.count(db).await.unwrap(), 0);
}

#[tokio::test]
#[queries]
async fn locks() {
    let server = Server::new("locks").await;
    let db = &server.db;
    db.migrate(JOBS).await.unwrap();
    let ann = insert!(Owner { name: "ann" }).id(db).await.unwrap();
    insert!(Owner { name: "bob" }).run(db).await.unwrap();
    insert!(Job { code: "a", region: "eu", owner_id: ann }).run(db).await.unwrap();
    insert!(Job { code: "b", region: "eu" }).run(db).await.unwrap();
    let locked = async |text: &str| {
        let text = format!("SET LOCK_TIMEOUT 0; UPDATE {text}");
        sql(text).execute(db).await.is_err()
    };
    db.write(async |tx| {
        let of_ann = jobs().filter(|j| j.id == 1 && j.owner().name == "ann").for_update();
        let of_ann = of_ann.to_vec(&tx).await?;
        assert_eq!(of_ann.len(), 1);
        // Others can read it meanwhile, but not change it.
        assert_eq!(jobs().filter(|j| j.code == "a").count(db).await?, 1);
        assert!(locked("jobs SET runs = 1 WHERE id = 1").await);
        assert!(locked("owners SET name = 'x' WHERE id = 1").await);
        assert!(!locked("jobs SET runs = 1 WHERE id = 2").await);
        let left =
            jobs().left_join(owners(), |j, o| j.owner_id == o.id).select(|(j, o)| (j.id, o.name));
        assert_eq!(left.for_update().to_vec(&tx).await?.len(), 2);
        assert!(locked("jobs SET runs = 1 WHERE id = 2").await);
        Ok(())
    })
    .await
    .unwrap();
    server.end().await;
}

#[queria_sqlserver::test]
#[queries]
async fn json(db: Db) {
    #[table("docs")]
    #[derive(Clone, Debug, PartialEq)]
    struct Doc {
        #[key]
        id: i64,
        body: Option<serde_json::Value>,
    }
    let db = &db;
    let create =
        "CREATE TABLE docs (id INT PRIMARY KEY, body NVARCHAR(MAX) CHECK (ISJSON(body) = 1))";
    sql(create).execute(db).await.unwrap();
    let long = "x".repeat(9000);
    let body = json!({
        "name": "it's \"ok\"\n", "n": 1.5, "no": null, "yes": true, "list": [1, "a"],
        "inner": { "a": { "b": 2 } }, "odd key.$\"ç": "found", "long": long,
    });
    docs()
        .insert(db, [&Doc { id: 1, body: Some(body.clone()) }, &Doc { id: 2, body: None }])
        .await
        .unwrap();
    assert_eq!(docs().filter(|d| d.id == 1).one(db).await.unwrap().body, Some(body.clone()));
    for key in ["name", "n", "no", "yes", "list", "inner", "odd key.$\"ç", "long", "Name"] {
        let one = docs().filter(|d| d.id == 1);
        let found = one.select(|d| (d.body.get(key), d.body.get_text(key), d.body.has_key(key)));
        let (value, text, has) = found.one(db).await.unwrap();
        assert_eq!(value.as_ref(), body.get(key), "{key}");
        assert_eq!(has, body.get(key).is_some(), "{key}");
        let expected = body.get(key).filter(|v| !v.is_null()).map(|v| match v {
            serde_json::Value::String(text) => text.clone(),
            other => other.to_string(),
        });
        // The server keeps the text of what is nested as it was.
        assert_eq!(text, expected, "{key}");
    }
    let deep = docs().filter(|d| d.id == 1).select(|d| d.body.get("inner").get("a").get_text("b"));
    assert_eq!(deep.one(db).await.unwrap().as_deref(), Some("2"));
    assert_eq!(docs().filter(|d| d.body.get_text("yes") == "true").count(db).await.unwrap(), 1);
    let none = docs().filter(|d| d.id == 2).select(|d| (d.body.get("n"), d.body.has_key("n")));
    assert_eq!(none.one(db).await.unwrap(), (None, false));

    // What isn't an object has no members.
    sql("ALTER TABLE docs ADD plain NVARCHAR(MAX)").execute(db).await.unwrap();
    #[table("docs", cols = Plains)]
    #[derive(Clone, Debug, PartialEq)]
    struct Plain {
        #[key]
        id: i64,
        plain: Option<serde_json::Value>,
    }
    let others = [
        json!(5),
        json!(null),
        json!("{\"0\": 1}"),
        json!(true),
        json!([7, { "0": 1 }]),
        json!({ "0": 8 }),
    ];
    insert!(Plain { id: 10 + i as i64, plain: o } for (i, o) in others.iter().enumerate())
        .run(db)
        .await
        .unwrap();
    sql("UPDATE docs SET plain = CHAR(10) + ' ' + plain").execute(db).await.unwrap();
    let read = plains().filter(|d| d.id >= 10).order_by(|d| d.id);
    let read = read.select(|d| (d.plain.get("0"), d.plain.get_text("0"), d.plain.has_key("0")));
    let read = read.to_vec(db).await.unwrap();
    assert_eq!(read[..5], [const { (None, None, false) }; 5]);
    assert_eq!(read[5], (Some(json!(8)), Some("8".to_owned()), true));
    let gone = docs().everything().returning(|d| d.body.get("n")).delete(db).await;
    assert!(gone.unwrap_err().to_string().contains("no links or queries"));
    let most = docs().totals().select(|t| t.max(|d| d.body.get_text("n"))).one(db).await;
    assert!(most.unwrap_err().to_string().contains("can't have a query in it"));
}

#[tokio::test(flavor = "multi_thread")]
async fn migrations() {
    let server = Server::new("migrations").await;
    let db = &server.db;
    let good = Migration { name: "V1__a.sql", sql: "CREATE TABLE a (id INT); -- GO\nSELECT 1;" };
    let bad = Migration {
        name: "V2__b.sql",
        sql: "CREATE TABLE b (id INT);\nGO\n-- ação\nSELECT 1;\nCREATE TABLE c (id nothing);",
    };
    let error = db.migrate(&[good, bad]).await.unwrap_err().to_string();
    assert!(error.contains("`V2__b.sql`, line 5: ") && error.contains("nothing"), "{error}");
    // The first is kept, and the second left nothing behind.
    let tables: Vec<String> = db.schema().await.unwrap().tables.into_keys().collect();
    assert_eq!(tables, ["a", "queria_migrations"]);
    // An error in the middle of a batch stops it, and one that ends the transaction too.
    for wrong in [
        "CREATE TABLE b (id INT PRIMARY KEY);\nINSERT INTO b VALUES (1), (1);\nCREATE TABLE d (id INT);",
        "CREATE TABLE b (id INT);\n\nINSERT INTO b VALUES (CAST('x' AS INT));",
        "CREATE TABLE b (id INT);\nGO 2",
        "CREATE TABLE b (id INT);\nCOMMIT",
    ] {
        let wrong = Migration { sql: wrong, ..bad };
        let error = db.migrate(&[good, wrong]).await.unwrap_err();
        assert!(
            matches!(&error, Error::Migration(text) if text.contains("`V2__b.sql`")),
            "{error}"
        );
        let tables = db.schema().await.unwrap().tables.len();
        if wrong.sql.ends_with("COMMIT") {
            assert!(error.to_string().contains("ends a transaction itself"), "{error}");
            sql("DROP TABLE b").execute(db).await.unwrap();
        } else {
            assert_eq!(tables, 2, "{error}");
        }
    }

    let procedure = Migration {
        name: "V2__b.sql",
        sql: "SET LANGUAGE Deutsch; SET ANSI_NULLS OFF
              GO
              CREATE PROCEDURE f AS BEGIN SELECT 'GO
GO
'; END;
              GO
              CREATE VIEW v AS SELECT id FROM a;
              GO
              INSERT INTO a VALUES (1);
              GO 3
              USE master;",
    };
    let index = Migration {
        name: "V3__settings.sql",
        sql: "-- no-transaction\nALTER DATABASE CURRENT SET ALLOW_SNAPSHOT_ISOLATION ON;",
    };
    let all = [good, procedure, index];
    // Several programs at the same time.
    let runs: Vec<_> = (0..4)
        .map(|_| {
            let db = Db::connect(&server.url).unwrap();
            tokio::spawn(async move { db.migrate(&all).await.unwrap() })
        })
        .collect();
    let mut applied = 0;
    for run in runs {
        applied += run.await.unwrap();
    }
    assert_eq!(applied, 2);
    assert_eq!(sql("SELECT COUNT(*) FROM v").one::<i64>(db).await.unwrap(), 3);
    // A setting that ends every other connection, also those that wait for their turn.
    let versions = Migration {
        name: "V4__versions.sql",
        sql: "-- no-transaction
              WAITFOR DELAY '00:00:01';
              ALTER DATABASE CURRENT SET READ_COMMITTED_SNAPSHOT ON WITH ROLLBACK IMMEDIATE;",
    };
    let all = [good, procedure, index, versions];
    let runs: Vec<_> = (0..4)
        .map(|_| {
            let db = Db::connect(&server.url).unwrap();
            tokio::spawn(async move { db.migrate(&all).await })
        })
        .collect();
    let mut applied = Vec::new();
    for run in runs {
        applied.push(run.await.unwrap().unwrap());
    }
    applied.sort_unstable();
    assert_eq!(applied, [0, 0, 0, 1]);
    let changed = Migration { sql: "SELECT 2;", ..good };
    let error = db.migrate(&[changed]).await.unwrap_err().to_string();
    assert!(error.contains("`V1__a.sql` was changed after it ran"), "{error}");
    let late =
        Migration { name: "V5__late.sql", sql: "-- no-transaction\nCREATE TABLE a (b INT);" };
    let error = db.migrate(&[good, procedure, index, versions, late]).await.unwrap_err();
    assert!(error.to_string().contains("`V5__late.sql`, line 2: "), "{error}");
    let error = db.migrate(&all).await.unwrap_err().to_string();
    assert!(error.contains("`V5__late.sql` stopped halfway earlier"), "{error}");
    server.end().await;
}

#[tokio::test]
async fn check_reports_every_difference() {
    #[table("samples", cols = Wrong)]
    #[allow(dead_code)]
    struct WrongRow {
        id: String,
        code: i64,
        cost: Option<f64>,
        flag: bool,
        meta: Option<serde_json::Value>,
        doubled: Option<i64>,
        nothing: i64,
    }
    let server = Server::new("check").await;
    server.db.migrate(TYPES).await.unwrap();
    let Err(Error::Schema(problems)) = server.db.check_schema(&[WrongRow::TABLE]).await else {
        panic!("it should fail");
    };
    let expected = [
        "`samples.id` is uniqueidentifier, which isn't Text",
        "`samples.id` is in the primary key, so it needs `#[key]`",
        "`samples.code` is varchar(20), which isn't Int",
        "`samples.flag` can be NULL, so it must be an `Option`",
        "`samples.meta` can't be NULL, so it isn't an `Option`",
        "`samples.doubled` is generated, so it needs `#[generated]`",
        "`samples.nothing` doesn't exist",
    ];
    assert_eq!(problems, expected);
    server.end().await;
}

#[test]
fn addresses_without_a_server_fail_when_used() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let db = Db::connect("sqlserver://nobody@127.0.0.1:1/nothing").unwrap();
        let error = sql("SELECT 1").one::<i64>(&db).await.unwrap_err();
        assert!(error.to_string().contains("can't connect to 127.0.0.1:1: "), "{error}");
        // A server that nobody vouches for.
        let url = std::env::var("QUERIA_SQLSERVER_URL").unwrap();
        let strict = url.split('?').next().unwrap();
        let error = sql("SELECT 1").one::<i64>(&Db::connect(strict).unwrap()).await.unwrap_err();
        assert!(error.to_string().contains("trust_server_certificate=true"), "{error}");
        let plain = Db::connect(&format!("{strict}?encrypt=false")).unwrap();
        assert_eq!(sql("SELECT 1").one::<i64>(&plain).await.unwrap(), 1);
        let encrypted =
            "SELECT encrypt_option FROM sys.dm_exec_connections WHERE session_id = @@SPID";
        let trusted = Db::connect(&url).unwrap();
        assert_eq!(sql(encrypted).one::<String>(&trusted).await.unwrap(), "TRUE");
        let wrong = strict.replace("sa:", "sa:x");
        let wrong = Db::connect(&format!("{wrong}?trust_server_certificate=true")).unwrap();
        let error = sql("SELECT 1").one::<i64>(&wrong).await.unwrap_err();
        assert!(error.to_string().contains("Login failed for user 'sa'"), "{error}");
    });
}
