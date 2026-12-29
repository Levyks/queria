use super::*;
use crate::adapter::{Error, test};

fn filled(db: &Db) {
    fill(db).unwrap();
}

#[queries]
mod q {
    use super::*;

    pub fn by_phases(db: &Db, phases: i64) -> Result<Vec<Meter>> {
        meters().filter(|m| m.phases == phases).order_by(|m| m.id).to_vec(db)
    }

    pub fn failing(c: Changes, attempts: i64) -> Cond {
        c.state == State::Failed && c.attempts >= attempts
    }

    pub fn wanted(states: &[State], meter: Option<&str>) -> Selected<i64> {
        let mut query = changes().order_by(|c| c.seq);
        if let Some(meter) = meter {
            query = query.filter(|c| c.meter_id == meter);
        }
        query.filter(|c| Cond::any(states.iter().map(|s| c.state == *s))).select(|c| c.seq)
    }

    pub fn streets(db: &Db) -> Result<Vec<(i64, Option<String>)>> {
        changes().order_by_desc(|c| c.seq).select(|c| (c.seq, c.meter().r#box().street)).to_vec(db)
    }

    pub fn summaries(db: &Db) -> Result<Vec<Summary>> {
        meters()
            .order_by(|m| m.id)
            .select(|m| {
                row!(Summary {
                    m.id,
                    street: m.r#box().street,
                    failed: m.changes().filter(|c| c.state == State::Failed).count(),
                    last: m.changes().order_by_desc(|c| c.seq).first(|c| c.state),
                    most: m.changes().max(|c| c.attempts),
                    delivery: m.changes().min(|c| c.delivery),
                    all: i64 = m.changes().count(),
                })
            })
            .to_vec(db)
    }

    pub fn models(db: &Db) -> Result<Vec<(String, i64, i64, i64)>> {
        meters()
            .join(changes(), |m, c| m.id == c.meter_id)
            .group_by(|(m, _)| m.model)
            .having(|g| g.count() > 1)
            .order_by_desc(|g| g.count())
            .select(|g| {
                (
                    g.key,
                    g.count(),
                    g.count_where(|(_, c)| c.state == State::Failed),
                    g.sum(|(_, c)| c.attempts),
                )
            })
            .to_vec(db)
    }
}
use q::Summary;

#[test(MIGRATIONS)]
fn whole_rows(db: Db) {
    filled(&db);
    let rows = q::by_phases(&db, 3).unwrap();
    assert_eq!(rows.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["m1", "m2"]);
    assert_eq!(rows[0].asset_no.as_deref(), Some("A1"));
    assert!(rows[0].active);
}

#[test(MIGRATIONS)]
fn conditions_compose(db: Db) {
    filled(&db);
    let list = |q: Selected<i64>| q.to_vec(&db).unwrap();
    assert_eq!(list(changes().filter(|c| q::failing(c, 3)).select(|c| c.seq)), [1]);
    assert_eq!(list(q::wanted(&[State::Failed, State::Sent], None)), [1, 2, 4]);
    assert_eq!(list(q::wanted(&[State::Failed, State::Sent], Some("m1"))), [1, 4]);
    assert_eq!(list(q::wanted(&[], None)), [0; 0]);
}

#[test(MIGRATIONS)]
fn links(db: Db) {
    filled(&db);
    let street = |s: &str| Some(s.to_owned());
    assert_eq!(
        q::streets(&db).unwrap(),
        [(4, street("Oak")), (3, street("Elm")), (2, street("Elm")), (1, street("Oak"))]
    );
    let summary = |id: &str, street: Option<&str>, failed, last, most| Summary {
        id: id.into(),
        street: street.map(Into::into),
        failed,
        last,
        most,
        delivery: None,
        all: if most.is_some() { 2 } else { 0 },
    };
    assert_eq!(
        q::summaries(&db).unwrap(),
        [
            summary("m1", Some("Oak"), 1, Some(State::Sent), Some(3)),
            summary("m2", Some("Elm"), 1, Some(State::Pending), Some(1)),
            summary("m3", None, 0, None, None),
        ]
    );
}

#[test(MIGRATIONS)]
#[queries]
fn joins_and_groups(db: Db) {
    filled(&db);
    assert_eq!(q::models(&db).unwrap(), [("X".to_owned(), 4, 2, 4)]);

    let rows: Vec<(String, Option<Box_>)> = meters()
        .left_join(boxes(), |m, b| m.box_id == b.id)
        .order_by(|(m, _)| m.id)
        .select(|(m, b)| (m.id, b))
        .to_vec(&db)
        .unwrap();
    assert_eq!(rows[1].1.as_ref().unwrap().street, "Elm");
    assert_eq!(rows[2].1, None);

    // Three tables stay one flat tuple.
    let rows: Vec<(i64, String, Option<String>)> = changes()
        .join(meters(), |c, m| c.meter_id == m.id)
        .left_join(boxes(), |(_, m), b| m.box_id == b.id && b.street == "Oak")
        .order_by(|(c, _, _)| c.seq)
        .select(|(c, m, b)| (c.seq, m.model, b.street))
        .to_vec(&db)
        .unwrap();
    assert_eq!(rows[0], (1, "X".into(), Some("Oak".into())));
    assert_eq!(rows[1], (2, "X".into(), None));

    let totals = changes()
        .totals()
        .select(|t| {
            (t.count(), t.max(|c| c.attempts), t.avg(|c| c.attempts), t.sum(|c| c.attempts))
        })
        .one(&db)
        .unwrap();
    assert_eq!(totals, (4, Some(3), Some(1.0), Some(4)));

    let by_two: Vec<(String, State, i64)> = changes()
        .group_by(|c| (c.meter_id, c.state))
        .order_by(|g| (g.key.0, g.key.1))
        .select(|g| (g.key.0, g.key.1, g.count()))
        .to_vec(&db)
        .unwrap();
    assert_eq!(by_two.len(), 4);
}

#[test(MIGRATIONS)]
#[queries]
fn subqueries(db: Db) {
    filled(&db);
    let ids = |q: Selected<String>| q.to_vec(&db).unwrap();
    let id = |q: Query<Meters>| ids(q.order_by(|m| m.id).select(|m| m.id));

    assert_eq!(id(meters().filter(|m| m.changes().any(|c| c.attempts > 2))), ["m1"]);
    assert_eq!(id(meters().filter(|m| !m.changes().exist())), ["m3"]);
    let failed = changes().filter(|c| c.state == State::Failed).select(|c| c.meter_id);
    assert_eq!(id(meters().filter(|m| m.id.is_in(failed))), ["m1", "m2"]);
    assert_eq!(id(meters().filter(|m| m.id.is_in(["m3", "m1", "m9"]))), ["m1", "m3"]);
    assert_eq!(id(meters().filter(|m| m.id.is_in(Vec::<String>::new()))), [""; 0]);
    assert_eq!(id(meters().filter(|m| m.r#box().street == "Elm")), ["m2"]);
    // A subquery may use the row around it.
    let own = meters()
        .filter(|m| changes().filter(|c| c.meter_id == m.id && c.attempts == 1).is_not_empty());
    assert_eq!(id(own), ["m2"]);
    let most = meters().filter(|m| m.phases == meters().select(|x| x.phases).take(1).as_value());
    assert!(!id(most).is_empty());
}

#[test(MIGRATIONS)]
#[queries]
fn nulls(db: Db) {
    filled(&db);
    let id = |q: Query<Meters>| q.order_by(|m| m.id).select(|m| m.id).to_vec(&db).unwrap();
    // As in SQL, NULL is neither equal nor different.
    assert_eq!(id(meters().filter(|m| m.asset_no != "A1")), ["m2"]);
    assert_eq!(id(meters().filter(|m| m.asset_no.is_distinct_from("A1"))), ["m2", "m3"]);
    let nobody: Option<String> = None;
    assert_eq!(id(meters().filter(|m| !m.asset_no.is_distinct_from(&nobody))), ["m3"]);
    assert_eq!(id(meters().filter(|m| m.asset_no.is_null())), ["m3"]);
    assert_eq!(id(meters().filter(|m| m.asset_no.coalesce("none") == "none")), ["m3"]);
    // A comparison with NULL is read as `false`, unless the type has room for more.
    let equal = meters()
        .order_by(|m| m.id)
        .select(|m| (m.asset_no == "A1", (m.asset_no == "A1").nullable()));
    let read = equal.to_vec(&db).unwrap();
    assert_eq!(read, [(true, Some(true)), (false, Some(false)), (false, None)]);
    // NULLs come last by default, in either direction.
    let order = |q: Query<Meters>| q.select(|m| m.id).to_vec(&db).unwrap();
    assert_eq!(order(meters().order_by(|m| m.asset_no.asc().nulls_first())), ["m3", "m1", "m2"]);
    assert_eq!(order(meters().order_by(|m| m.asset_no.desc().nulls_last())), ["m2", "m1", "m3"]);
    assert_eq!(order(meters().order_by(|m| m.asset_no.desc().nulls_first())), ["m3", "m2", "m1"]);
}

#[test(MIGRATIONS)]
#[queries]
fn one_or_many(db: Db) {
    filled(&db);
    let model = |x: &str| meters().filter(|m| m.model == x).order_by(|m| m.id);
    assert_eq!(model("X").first(&db).unwrap().unwrap().id, "m1");
    assert_eq!(model("Z").first(&db).unwrap(), None);
    assert_eq!(model("Y").one(&db).unwrap().id, "m3");
    assert!(matches!(model("Z").one(&db), Err(Error::NoRows)));
    assert!(matches!(model("X").one(&db), Err(Error::TooManyRows)));
    assert!(matches!(model("X").optional(&db), Err(Error::TooManyRows)));
    assert_eq!(model("X").count(&db).unwrap(), 2);
    assert!(model("X").exists(&db).unwrap());
    assert!(!model("Z").exists(&db).unwrap());
    let ids = |q: Query<Meters>| q.select(|m| m.id).to_vec(&db).unwrap();
    assert_eq!(ids(meters().order_by(|m| m.id).skip(1)), ["m2", "m3"]);
    assert_eq!(ids(meters().order_by(|m| m.id).skip(1).take(1)), ["m2"]);
    assert_eq!(meters().order_by(|m| m.id).take(2).count(&db).unwrap(), 2);
    assert_eq!(changes().max(&db, |c| c.attempts).unwrap(), Some(3));
    assert_eq!(changes().filter(|c| c.seq > 9).sum(&db, |c| c.attempts).unwrap(), None);
    let models = meters().order_by(|m| m.model).select(|m| m.model).distinct().to_vec(&db);
    assert_eq!(models.unwrap(), ["X", "Y"]);

    let mut seen = Vec::new();
    meters()
        .order_by(|m| m.id)
        .each(&db, |m| {
            seen.push(m.id);
            Ok(())
        })
        .unwrap();
    assert_eq!(seen, ["m1", "m2", "m3"]);
}

#[test(MIGRATIONS)]
#[queries]
fn parents_with_children(db: Db) {
    filled(&db);
    let all = meters()
        .order_by(|m| m.id)
        .with_many(|m| m.changes().order_by_desc(|c| c.seq))
        .to_vec(&db)
        .unwrap();
    let seqs: Vec<(&str, Vec<i64>)> =
        all.iter().map(|(m, c)| (m.id.as_str(), c.iter().map(|c| c.seq).collect())).collect();
    assert_eq!(seqs, [("m1", vec![4, 1]), ("m2", vec![3, 2]), ("m3", vec![])]);

    let (meter, states) = meters()
        .filter(|m| m.id == "m2")
        .with_many(|m| m.changes().filter(|c| c.attempts > 0).select(|c| c.state))
        .one(&db)
        .unwrap();
    assert_eq!((meter.id.as_str(), states), ("m2", vec![State::Pending]));
}

#[test(MIGRATIONS)]
#[queries]
fn functions(db: Db) {
    filled(&db);
    let first = |c: Changes| -> Cond { c.seq == 1 };
    let texts = meters()
        .filter(|m| m.id == "m1")
        .select(|m| {
            (
                m.model.to_lowercase(),
                m.id.concat("-").concat(m.model),
                m.id.char_count(),
                m.id.contains("1"),
                m.id.starts_with("M%"),
                m.id.ends_with("1"),
                m.id.substring(1, 1),
                m.phases.to_text(),
            )
        })
        .one(&db)
        .unwrap();
    assert_eq!(texts, ("x".into(), "m1-X".into(), 2, true, false, true, "1".into(), "3".into()));
    let dates = changes()
        .filter(first)
        .select(|c| {
            (
                (c.at.year(), c.at.month(), c.at.day(), c.at.hour(), c.at.minute(), c.at.second()),
                c.at.start_of_day(),
                c.at.start_of_month(),
                c.at.start_of_year(),
                c.at.add_days(30),
                c.at.add_months(-1),
                c.at.add_seconds(-15),
                c.at.seconds_since(day(1).with().hour(9).build().unwrap()),
            )
        })
        .one(&db)
        .unwrap();
    use jiff::civil::date;
    assert_eq!(dates.0, (2026, 3, 1, 10, 30, 15));
    assert_eq!(dates.1, date(2026, 3, 1).at(0, 0, 0, 0));
    assert_eq!(dates.2, date(2026, 3, 1).at(0, 0, 0, 0));
    assert_eq!(dates.3, date(2026, 1, 1).at(0, 0, 0, 0));
    assert_eq!(dates.4, date(2026, 3, 31).at(10, 30, 15, 0));
    assert_eq!(dates.5, date(2026, 2, 1).at(10, 30, 15, 0));
    assert_eq!(dates.6, date(2026, 3, 1).at(10, 30, 0, 0));
    assert_eq!(dates.7, 3600);

    let numbers = changes()
        .filter(first)
        .select(|c| {
            (
                c.attempts + 1,
                c.attempts * 2 - 1,
                c.attempts.divide(2),
                c.attempts.divide(0),
                c.attempts.remainder(2),
                (value(0) - c.attempts).abs(),
                case(c.attempts > 2, "many").when(c.attempts > 0, "some").otherwise("none"),
            )
        })
        .one(&db)
        .unwrap();
    assert_eq!(numbers, (4, 5, Some(1.5), None, Some(1), 3, "many".into()));
}

sql_fn! {
    /// Every 2 twice.
    fn doubled(text: String) -> String = "REPLACE({0}, '2', '22')";
    fn one_of(text: String, a: String, b: String) -> bool = "{0} = {1} OR {0} = {2}";
}

#[test(MIGRATIONS)]
#[queries]
fn own_functions_and_raw_sql(db: Db) {
    filled(&db);
    let found = meters().filter(|m| doubled(m.id) == "m22").select(|m| m.id).one(&db).unwrap();
    assert_eq!(found, "m2");
    // Its `OR` doesn't reach the condition beside it.
    let none = meters().filter(|m| m.model == "none" && one_of(m.id, "m1", "m2"));
    assert_eq!(none.count(&db).unwrap(), 0);
    let none = meters().filter(|m| m.model == "none").filter(|m| one_of(m.id, "m1", "m2"));
    assert_eq!(none.count(&db).unwrap(), 0);

    #[derive(FromRow, Debug, PartialEq)]
    struct Busy {
        meter: String,
        #[column("n")]
        changes: i64,
    }
    let text = "SELECT meter_id AS meter, COUNT(*) AS n FROM changes WHERE seq < ? \
                GROUP BY meter_id ORDER BY meter_id";
    let busy: Vec<Busy> = sql(text).bind(3).to_vec(&db).unwrap();
    assert_eq!(
        busy,
        [Busy { meter: "m1".into(), changes: 1 }, Busy { meter: "m2".into(), changes: 1 }]
    );
    let pair: (String, i64) =
        sql("SELECT id, phases FROM meters WHERE id = ?").bind("m3").one(&db).unwrap();
    assert_eq!(pair, ("m3".to_owned(), 1));
    let text = sql("SELECT street FROM boxes").one::<String>(&db);
    assert!(matches!(text, Err(Error::TooManyRows)));
}
