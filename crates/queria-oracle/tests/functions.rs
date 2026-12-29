//! Every common function gives what the same calculation in Rust gives: for NULL, negative
//! numbers, fractions, and dates before 1970. See `common` for how to run it.

mod common;

use common::Server;
use jiff::civil::{Date, DateTime};
use jiff::{Span, Timestamp, ToSpan as _, tz::TimeZone};
use queria_oracle::prelude::*;
use rust_decimal::Decimal;

#[table("moments")]
#[derive(Clone, Debug, PartialEq)]
struct Moment {
    #[key]
    id: i64,
    day: Option<Date>,
    /// In a `DATE`, which has no fractions.
    whole: Option<DateTime>,
    local: Option<DateTime>,
    seen: Option<Timestamp>,
}

fn moments_to_try() -> Vec<DateTime> {
    [
        "2026-03-05T10:30:15.75",
        "1969-12-31T23:59:59.250001",
        "1970-01-01T00:00:00",
        "1899-12-31T00:00:00.999999",
        "2024-02-29T12:00:00.5",
        "2026-02-28T23:59:59",
        "2026-01-31T06:07:08.9",
        "1700-07-01T01:02:03",
    ]
    .map(|text| text.parse().unwrap())
    .to_vec()
}

/// Without the fraction, towards the past.
fn seconds(at: DateTime) -> DateTime {
    at.with().subsec_nanosecond(0).build().unwrap()
}

fn add(at: DateTime, span: Span) -> DateTime {
    at.checked_add(span).unwrap()
}

#[tokio::test]
#[queries]
async fn dates() {
    let server = Server::new().await;
    let db = &server.db;
    sql("CREATE TABLE moments (id NUMBER(9) PRIMARY KEY, day DATE, whole DATE, local TIMESTAMP(6),
         seen TIMESTAMP(6) WITH TIME ZONE)")
    .execute(db)
    .await
    .unwrap();
    let list = moments_to_try();
    let zoned = |at: DateTime| TimeZone::UTC.to_timestamp(at).unwrap();
    let rows: Vec<_> = (0..)
        .zip(&list)
        .map(|(id, at)| Moment {
            id,
            day: Some(at.date()),
            whole: Some(seconds(*at)),
            local: Some(*at),
            seen: Some(zoned(*at)),
        })
        .collect();
    moments().insert(db, &rows).await.unwrap();
    insert!(Moment { id: 100 }).run(db).await.unwrap();
    // Written in another zone, where it is another day.
    sql("UPDATE moments SET seen = seen AT TIME ZONE '-11:30'").execute(db).await.unwrap();
    let base: DateTime = "2000-06-15T12:30:30.5".parse().unwrap();

    macro_rules! parts {
        ($column:ident, $to:expr) => {
            for (id, at) in (0..).zip(&list) {
                let at: DateTime = $to(*at);
                let one = moments().filter(|m| m.id.eq(id));
                let found = one.clone().select(|m| {
                    (
                        (m.$column.year(), m.$column.month(), m.$column.day()),
                        (m.$column.hour(), m.$column.minute(), m.$column.second()),
                    )
                });
                let date = (Some(at.year().into()), Some(at.month().into()), Some(at.day().into()));
                let time =
                    (Some(at.hour().into()), Some(at.minute().into()), Some(at.second().into()));
                assert_eq!(found.one(db).await.unwrap(), (date, time), "{at}");
            }
            let null = moments().filter(|m| m.id.eq(100)).select(|m| {
                (
                    m.$column.year(),
                    m.$column.second(),
                    m.$column.start_of_day(),
                    m.$column.add_months(1),
                    m.$column.add_days(1),
                    m.$column.seconds_since(m.$column),
                )
            });
            assert_eq!(null.one(db).await.unwrap(), (None, None, None, None, None, None));
        };
    }
    parts!(day, |at: DateTime| at.date().at(0, 0, 0, 0));
    parts!(whole, seconds);
    parts!(local, |at| at);
    parts!(seen, |at| at);

    macro_rules! calculations {
        ($column:ident, $to:expr, $value:expr) => {
            for (id, at) in (0..).zip(&list) {
                let at: DateTime = $to(*at);
                let value = $value;
                let one = || moments().filter(|m| m.id.eq(id));
                let found = one().select(|m| {
                    (
                        m.$column.start_of_day(),
                        m.$column.start_of_month(),
                        m.$column.start_of_year(),
                    )
                });
                let first = at.date().first_of_month();
                let start = |date: Date| Some(value(date.at(0, 0, 0, 0)));
                let expected = (start(at.date()), start(first), start(at.date().first_of_year()));
                assert_eq!(found.one(db).await.unwrap(), expected, "{at}");
                for n in [-1_000_000_i64, -86_401, -13, -1, 0, 1, 2, 11, 12, 37, 100_000] {
                    let found =
                        one().select(|m| (m.$column.add_seconds(n), m.$column.add_days(n / 100)));
                    let expected =
                        (Some(value(add(at, n.seconds()))), Some(value(add(at, (n / 100).days()))));
                    assert_eq!(found.one(db).await.unwrap(), expected, "{at} and {n}");
                    let months = n % 1000;
                    let found = one().select(|m| m.$column.add_months(months)).one(db).await;
                    let expected = Some(value(add(at, months.months())));
                    assert_eq!(found.unwrap(), expected, "{at} and {months} months");
                }
                let whole = $to(base);
                let found = one().select(|m| m.$column.seconds_since(value(whole))).one(db).await;
                let expected = at.duration_since(whole).as_secs();
                assert_eq!(found.unwrap(), Some(expected), "{at}");
                // The value of the parameter first.
                let given = moments().filter(|m| m.id.eq(id)).select(|m| {
                    queria_oracle::value(value(whole))
                        .seconds_since(m.$column.coalesce(value(whole)))
                });
                assert_eq!(given.one(db).await.unwrap(), -expected, "{at}");
            }
        };
    }
    calculations!(day, |at: DateTime| at.date().at(0, 0, 0, 0), |at: DateTime| at.date());
    calculations!(whole, seconds, |at: DateTime| at);
    calculations!(local, |at| at, |at: DateTime| at);
    calculations!(seen, |at| at, zoned);
    // A `DATE` keeps whole seconds, and doesn't round.
    let nearly: DateTime = "2026-12-31T23:59:59.999999".parse().unwrap();
    moments().filter(|m| m.id == 100).update(db, |m| [m.whole.set(nearly)]).await.unwrap();
    let kept = moments().filter(|m| m.id == 100).select(|m| m.whole).one(db).await.unwrap();
    assert_eq!(kept, Some(seconds(nearly)));
    server.end().await;
}

#[table("amounts")]
#[derive(Clone, Debug, PartialEq)]
struct Amount {
    #[key]
    id: i64,
    whole: Option<i64>,
    exact: Option<Decimal>,
    ratio: Option<f64>,
    text: Option<String>,
}

#[tokio::test]
#[queries]
async fn numbers_and_texts() {
    let server = Server::new().await;
    let db = &server.db;
    sql("CREATE TABLE amounts (id NUMBER(9) PRIMARY KEY, whole NUMBER(18), exact NUMBER,
         ratio BINARY_DOUBLE, text VARCHAR2(100))")
    .execute(db)
    .await
    .unwrap();
    let numbers = ["-7.5", "-1", "-0.05", "0", "0.5", "2.25", "7", "123456789012.125"];
    let texts = ["12", " é a ", "-7", "%_\\", "aaa", "É", "x", "0"];
    let rows: Vec<_> = (0..)
        .zip(numbers.iter().zip(texts))
        .map(|(id, (number, text))| Amount {
            id,
            whole: Some(number.parse::<f64>().unwrap() as i64),
            exact: Some(number.parse().unwrap()),
            ratio: Some(number.parse().unwrap()),
            text: Some(text.to_owned()),
        })
        .collect();
    amounts().insert(db, &rows).await.unwrap();
    insert!(Amount { id: 100 }).run(db).await.unwrap();
    for row in &rows {
        let one = || amounts().filter(|a| a.id == row.id);
        let (whole, exact, float) = (row.whole.unwrap(), row.exact.unwrap(), row.ratio.unwrap());
        let found = one().select(|a| {
            (
                (a.whole.abs(), a.exact.abs(), a.ratio.abs()),
                (a.whole.floor(), a.exact.floor(), a.ratio.floor()),
                (a.whole.ceil(), a.exact.ceil(), a.ratio.ceil()),
                (a.whole.to_text(), a.exact.to_text(), a.ratio.to_text()),
                (a.whole.to_float(), a.exact.to_float(), -a.ratio),
            )
        });
        let found = found.one(db).await.unwrap();
        assert_eq!(found.0, (Some(whole.abs()), Some(exact.abs()), Some(float.abs())));
        assert_eq!(found.1, (Some(whole), Some(exact.floor()), Some(float.floor())));
        assert_eq!(found.2, (Some(whole), Some(exact.ceil()), Some(float.ceil())));
        let plain = |n: Decimal| Some(n.normalize().to_string());
        assert_eq!((found.3.0, found.3.1), (Some(whole.to_string()), plain(exact)));
        // With more digits than needed, such as -0.050000000000000003.
        let text = found.3.2.unwrap();
        assert_eq!(text.parse::<f64>().unwrap(), float);
        assert!(!text.contains(['e', 'E']) && !text.starts_with('.'), "{text}");
        assert_eq!(found.4, (Some(whole as f64), Some(float), Some(-float)));

        for places in [0_u8, 1, 3] {
            let found = one()
                .select(|a| (a.whole.round(places), a.exact.round(places), a.ratio.round(places)));
            // Halves go away from zero.
            let away = rust_decimal::RoundingStrategy::MidpointAwayFromZero;
            let expected = exact.round_dp_with_strategy(places.into(), away);
            let as_float: f64 = expected.to_string().parse().unwrap();
            let expected = (Some(whole), Some(expected), Some(as_float));
            assert_eq!(found.one(db).await.unwrap(), expected, "{exact} to {places}");
        }
        for by in [-3_i64, 2, 7] {
            let found = one().select(|a| {
                (
                    (
                        a.whole.divide(by),
                        a.exact.divide(Decimal::from(by)),
                        a.ratio.divide(by as f64),
                    ),
                    (
                        a.whole.remainder(by),
                        a.exact.remainder(Decimal::from(by)),
                        a.ratio.remainder(by as f64),
                    ),
                )
            });
            let (divided, rest) = found.one(db).await.unwrap();
            let near = |a: Option<f64>, b: f64| (a.unwrap() - b).abs() <= b.abs() * 1e-15;
            assert!(near(divided.0, whole as f64 / by as f64), "{whole} / {by}: {divided:?}");
            assert!(near(divided.1, float / by as f64), "{exact} / {by}: {divided:?}");
            assert!(near(divided.2, float / by as f64), "{float} / {by}: {divided:?}");
            let expected =
                (Some(whole % by), Some(exact % Decimal::from(by)), Some(float % by as f64));
            assert_eq!(rest, expected, "{exact} % {by}");
        }

        let text = row.text.as_deref().unwrap();
        let found = one().select(|a| {
            (
                (
                    a.text.to_lowercase(),
                    a.text.to_uppercase(),
                    a.text.trim(),
                    a.text.trim_start(),
                    a.text.trim_end(),
                ),
                (
                    a.text.char_count(),
                    a.text.substring(1, 2),
                    a.text.replace("a", "é"),
                    a.text.concat("!"),
                ),
                (
                    a.text.contains("a"),
                    a.text.starts_with("%"),
                    a.text.ends_with("\\"),
                    a.text.contains("_"),
                ),
            )
        });
        let (first, second, third) = found.one(db).await.unwrap();
        let own = |text: &str| Some(text.to_owned());
        assert_eq!(first.0, own(&text.to_lowercase()));
        assert_eq!(first.1, own(&text.to_uppercase()));
        assert_eq!(
            (first.2, first.3, first.4),
            (own(text.trim()), own(text.trim_start()), own(text.trim_end()))
        );
        assert_eq!(second.0, Some(text.chars().count() as i64));
        let middle: String = text.chars().skip(1).take(2).collect();
        // What is empty is NULL.
        assert_eq!(second.1, Some(middle).filter(|m| !m.is_empty()));
        assert_eq!((second.2, second.3), (own(&text.replace('a', "é")), own(&format!("{text}!"))));
        let expected =
            (text.contains('a'), text.starts_with('%'), text.ends_with('\\'), text.contains('_'));
        assert_eq!(third, expected);
        if let Ok(number) = text.parse::<i64>() {
            assert_eq!(one().select(|a| a.text.to_integer()).one(db).await.unwrap(), Some(number));
        }
    }
    let null = amounts().filter(|a| a.id == 100).select(|a| {
        (
            (
                a.whole.abs(),
                a.exact.round(1),
                a.ratio.floor(),
                a.exact.to_text(),
                a.ratio.to_float(),
            ),
            (a.whole.divide(2), a.exact.remainder(Decimal::ONE), a.whole.divide(a.whole)),
            (a.text.trim(), a.text.char_count(), a.text.to_integer(), a.text.substring(0, 1)),
            (
                a.text.contains("a"),
                a.text.is_distinct_from("a"),
                a.whole.coalesce(3),
                a.whole.is_null(),
            ),
        )
    });
    let (first, second, third, fourth) = null.one(db).await.unwrap();
    assert_eq!(first, (None, None, None, None, None));
    assert_eq!(second, (None, None, None));
    assert_eq!(third, (None, None, None, None));
    assert_eq!(fourth, (false, true, 3, true));
    let by_zero = amounts().filter(|a| a.id == 0);
    let by_zero = by_zero.select(|a| (a.ratio.divide(0.0), a.exact.remainder(Decimal::ZERO)));
    assert_eq!(by_zero.one(db).await.unwrap(), (None, None));

    let totals = amounts().totals().select(|t| {
        (
            (t.count(), t.count_where(|a| a.whole > 0), t.count_distinct(|a| a.whole)),
            (t.sum(|a| a.whole), t.sum(|a| a.exact), t.sum(|a| a.ratio)),
            (t.avg(|a| a.whole), t.min(|a| a.exact), t.max(|a| a.text)),
        )
    });
    let (counts, sums, others) = totals.one(db).await.unwrap();
    let whole: Vec<i64> = rows.iter().filter_map(|r| r.whole).collect();
    let distinct: std::collections::HashSet<_> = whole.iter().collect();
    let positive = whole.iter().filter(|n| **n > 0).count();
    assert_eq!(counts, (9, positive as i64, distinct.len() as i64));
    let sum: i64 = whole.iter().sum();
    let exact: Decimal = rows.iter().filter_map(|r| r.exact).sum();
    assert_eq!((sums.0, sums.1), (Some(sum), Some(exact)));
    assert!((sums.2.unwrap() - exact.to_string().parse::<f64>().unwrap()).abs() < 1e-3);
    assert!((others.0.unwrap() - sum as f64 / 8.0).abs() < 1e-3);
    assert_eq!((others.1, others.2), (rows[0].exact, Some("É".to_owned())));
    server.end().await;
}
