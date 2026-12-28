use std::cell::Cell;

use super::*;
use crate::adapter::{self, Error, ErrorKind, test};

#[test(MIGRATIONS)]
#[queries]
fn inserts(db: Db) {
    fill(&db).unwrap();
    let state = State::Pending;
    let id = insert!(Change { meter_id: "m3", state, at: day(9) }).id(&db).unwrap();
    assert_eq!(id, 5);
    let row = changes().filter(|c| c.seq == id).one(&db).unwrap();
    assert_eq!((row.attempts, row.r#async, row.delivery, row.at), (0, false, None, day(9)));

    let twice = insert!(Meter { id: "m1", model: "Z" }).run(&db).unwrap_err();
    assert!(twice.is_unique_violation());
    assert_eq!(insert!(Meter { id: "m1", model: "Z" }).or_ignore().run(&db).unwrap(), 0);
    assert_eq!(meters().filter(|m| m.model == "Z").count(&db).unwrap(), 0);

    let names = ["a", "b", "c"];
    let made = insert!(Setting { name: *n, body: "x", created: 1, updated: 1 } for n in &names);
    assert_eq!(made.run(&db).unwrap(), 3);
    let none: [&str; 0] = [];
    let made = insert!(Setting { name: n, body: "x", created: 1, updated: 1 } for n in none);
    assert_eq!(made.run(&db).unwrap(), 0);
}

#[test(MIGRATIONS)]
#[queries]
fn upserts(db: Db) {
    let put = |body: &str, now: i64| {
        upsert!(Setting { name: "limit", body, created: now, updated: now } keep created).run(&db)
    };
    put("1", 10).unwrap();
    put("2", 20).unwrap();
    let row = settings().one(&db).unwrap();
    assert_eq!((row.body.as_str(), row.created, row.updated), ("2", 10, 20));
}

/// The ways to say what an update changes, with values that are borrowed, as the closure of
/// `write` can run again.
#[test(MIGRATIONS)]
#[queries]
fn ways_to_update(db: Db) {
    let (id, model) = ("m1".to_owned(), "x".to_owned());
    let (asset_no, active) = (Some("7".to_owned()), false);
    db.write(|tx| insert!(Meter { id: &id, model: &model, asset_no: &asset_no }).run(tx)).unwrap();
    let one = || meters().filter(|m| m.id == &id);
    let read = || one().select(|m| (m.model, m.asset_no, m.phases, m.active)).one(&db).unwrap();
    assert_eq!(read(), (model.clone(), asset_no.clone(), 1, true));

    let (model, asset_no) = ("y".to_owned(), Some("8".to_owned()));
    db.write(|tx| {
        one().update(tx, |m| set!(m { model: &model, asset_no: &asset_no, active }))?;
        one().update_one(tx, |m| set!(m { phases: m.phases + 1 }))
    })
    .unwrap();
    assert_eq!(read(), (model.clone(), asset_no.clone(), 2, false));

    let phases = 5;
    one().update(&db, |m| set!(m { phases, asset_no: None })).unwrap();
    assert_eq!(read(), (model, None, 5, false));

    let model = "z".to_owned();
    db.write(|tx| {
        one().update(tx, |m| {
            m.model = &model;
            m.phases -= 2;
            if !active {
                m.active = true;
            }
        })
    })
    .unwrap();
    assert_eq!(read(), (model, None, 3, true));

    // An `Option` of a reference, which `None` still has a type beside.
    let own = Some("9".to_owned());
    let no_text: Option<&str> = None;
    one().update(&db, |m| set!(m { asset_no: own.as_deref() })).unwrap();
    assert_eq!(read().1, own);
    one().update(&db, |m| set!(m { asset_no: no_text })).unwrap();
    assert_eq!(read().1, None);
    one()
        .update(&db, |m| {
            m.asset_no = own.as_ref();
        })
        .unwrap();
    assert_eq!(read().1, own);
    one().update(&db, |m| set!(m { asset_no: own.as_deref().map(Into::into) })).unwrap();
    insert!(Meter { id: "m9", model: "z", asset_no: own.as_deref(), box_id: None })
        .run(&db)
        .unwrap();
    assert_eq!(meters().filter(|m| m.asset_no == "9").count(&db).unwrap(), 2);
    let bound = sql("SELECT ?").bind(own.as_deref()).one::<Option<String>>(&db).unwrap();
    assert_eq!(bound, own);
    assert_eq!(sql("SELECT ?").bind(no_text).one::<Option<String>>(&db).unwrap(), None);
    meters().filter(|m| m.id == "m9").delete(&db).unwrap();
    // A literal can come first.
    assert_eq!(meters().filter(|m| 3 == m.phases && 2 < m.phases).count(&db).unwrap(), 1);
}

#[test(MIGRATIONS)]
#[queries]
fn updates_and_deletes(db: Db) {
    fill(&db).unwrap();
    let count = changes()
        .filter(|c| c.state == State::Failed)
        .update(&db, |c| [c.state.set(State::Pending), c.attempts.set(c.attempts + 1)])
        .unwrap();
    assert_eq!(count, 2);
    let attempts = changes().order_by(|c| c.seq).select(|c| c.attempts).to_vec(&db).unwrap();
    assert_eq!(attempts, [4, 1, 1, 0]);

    // Rows found, even when nothing in them changes.
    let one = |id: i64| changes().filter(move |c| c.seq == id);
    assert!(one(1).update_one(&db, |c| [c.attempts.set(4)]).unwrap());
    assert!(!one(99).update_one(&db, |c| [c.attempts.set(4)]).unwrap());
    assert!(matches!(
        changes().filter(|c| c.seq < 3).update_one(&db, |c| [c.attempts.set(77)]),
        Err(Error::TooManyRows)
    ));
    assert_eq!(changes().filter(|c| c.attempts == 77).count(&db).unwrap(), 0);

    // Through a link, and to nothing.
    let oak = changes().filter(|c| c.meter().r#box().street == "Oak");
    assert_eq!(oak.update(&db, |c| [c.delivery.set(None)]).unwrap(), 2);
    assert!(one(1).update_one(&db, |c| [c.delivery.set("d1")]).unwrap());

    assert!(matches!(changes().delete(&db), Err(Error::Unfiltered)));
    let all = changes().update(&db, |c| [c.attempts.set(0)]);
    assert!(matches!(all, Err(Error::Unfiltered)));
    assert!(one(1).delete_one(&db).unwrap());
    assert!(!one(1).delete_one(&db).unwrap());
    assert_eq!(changes().everything().delete(&db).unwrap(), 3);
    let oldest = meters().order_by(|m| m.id).take(1);
    assert_eq!(oldest.delete(&db).unwrap(), 1);
}

#[test(MIGRATIONS)]
fn errors_have_kinds(db: Db) {
    fill(&db).unwrap();
    let state = State::Failed;
    let error = insert!(Change { meter_id: "nobody", state, at: day(1) }).run(&db).unwrap_err();
    let Some(ErrorKind::ForeignKey(constraint)) = error.kind() else { panic!("{error:?}") };
    // Not every database says which one.
    assert!(constraint.name.is_none() || error.violates("changes_meter"));
    let delivery =
        |id: &'static str| insert!(Change { meter_id: "m1", state, delivery: id, at: day(1) });
    delivery("d").run(&db).unwrap();
    let error = delivery("d").run(&db).unwrap_err();
    assert!(error.is_unique_violation(), "{error:?}");
    let error = sql("SELEC 1").execute(&db).unwrap_err();
    assert!(matches!(error.kind(), Some(ErrorKind::Other)));
}

#[test(MIGRATIONS)]
#[queries]
fn transactions(db: Db) {
    let add = |name: &'static str| insert!(Setting { name, body: "", created: 0, updated: 0 });
    let names = || settings().order_by(|s| s.name).select(|s| s.name).to_vec(&db).unwrap();

    let failed: Result<()> = db.write(|tx| {
        add("a").run(tx)?;
        assert_eq!(settings().count(tx)?, 1);
        Err(Error::other("no"))
    });
    assert_eq!(failed.unwrap_err().to_string(), "no");
    assert!(names().is_empty());

    let told = Cell::new(0);
    db.write(|tx| {
        add("a").run(tx)?;
        tx.after_commit(|| told.set(told.get() + 1));
        let inner: Result<()> = tx.nested(|tx| {
            add("b").run(tx)?;
            tx.after_commit(|| told.set(told.get() + 100));
            add("a").run(tx)?;
            Ok(())
        });
        assert!(inner.unwrap_err().is_unique_violation());
        assert_eq!(told.get(), 0);
        add("c").run(tx)?;
        Ok(())
    })
    .unwrap();
    assert_eq!((names(), told.get()), (vec!["a".to_owned(), "c".to_owned()], 1));
}

#[test]
#[queries]
fn reads_see_one_moment(_: Db) {
    let db = crate::concurrent();
    let add = |name: &'static str| insert!(Setting { name, body: "", created: 0, updated: 0 });
    let names = || settings().order_by(|s| s.name).select(|s| s.name).to_vec(&db).unwrap();
    add("a").run(&db).unwrap();
    add("c").run(&db).unwrap();
    db.read(|tx| {
        assert_eq!(settings().count(tx)?, 2);
        add("z").run(&db)?;
        assert_eq!(settings().count(tx)?, 2);
        Ok(())
    })
    .unwrap();
    assert_eq!(names().len(), 3);
}

#[test(MIGRATIONS)]
#[queries]
fn concurrent_writers(db: Db) {
    insert!(Setting { name: "n", body: "", created: 0, updated: 0 }).run(&db).unwrap();
    let race = |add: &(dyn Fn() -> Result<u64> + Sync)| {
        settings().everything().update(&db, |s| [s.updated.set(0)]).unwrap();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| (0..25).for_each(|_| assert_eq!(add().unwrap(), 1)));
            }
        });
        assert_eq!(settings().select(|s| s.updated).one(&db).unwrap(), 100);
    };
    race(&|| {
        db.write(|tx| {
            let n = settings().select(|s| s.updated).for_update().one(tx)?;
            settings().everything().update(tx, |s| [s.updated.set(n + 1)])
        })
    });
    let strict = db.clone().serializable();
    race(&|| {
        strict.write(|tx| {
            let n = settings().select(|s| s.updated).one(tx)?;
            settings().everything().update(tx, |s| [s.updated.set(n + 1)])
        })
    });
}

#[test(MIGRATIONS)]
#[queries]
fn locking(db: Db) {
    fill(&db).unwrap();
    db.write(|tx| {
        let first = changes()
            .filter(|c| c.state == State::Pending)
            .order_by(|c| c.seq)
            .for_update()
            .first(tx)?
            .unwrap();
        changes()
            .filter(|c| c.seq == first.seq)
            .update_one(tx, |c| [c.state.set(State::GaveUp)])?;
        Ok(())
    })
    .unwrap();
    let stored: String = sql("SELECT state FROM changes WHERE seq = 3").one(&db).unwrap();
    assert_eq!(stored, "gave-up");
}

#[test(MIGRATIONS)]
#[queries]
fn shown_sql_is_what_runs(db: Db) {
    let many = insert!(Setting { name, body: "", created: 0, updated: 0 } for name in ["a", "b"]);
    let shown = many.to_sql().unwrap();
    assert_eq!((shown.len(), shown[0].repeat.len()), (1, 1));
    assert!(shown[0].to_string().ends_with("-- and once more with other values"));
    many.run(&db).unwrap();
    let a = settings().filter(|s| s.name == "a");
    for shown in [a.update_sql(|s| [s.body.set("x")]), a.delete_sql()] {
        let shown = shown.unwrap();
        let mut raw = sql(shown.sql);
        for param in shown.params {
            raw = match param {
                adapter::Value::Text(text) => raw.bind(text),
                other => panic!("{other:?}"),
            };
        }
        assert_eq!(raw.execute(&db).unwrap(), 1);
    }
    assert_eq!(settings().count(&db).unwrap(), 1);
    assert_eq!(sql(settings().count_sql().unwrap().sql).one::<i64>(&db).unwrap(), 1);
}

#[test]
#[queries]
fn transactions_by_hand(_: Db) {
    /// A transaction that lives longer than one closure.
    struct Work<'a>(adapter::WriteTx<'a>);
    impl Work<'_> {
        fn add(&self, name: &str) -> Result<u64> {
            insert!(Setting { name, body: "", created: 0, updated: 0 }).run(&self.0)
        }
    }
    let db = crate::concurrent();
    let names = || settings().order_by(|s| s.name).select(|s| s.name).to_vec(&db).unwrap();
    let told = Cell::new(0);

    let work = Work(db.begin().unwrap());
    work.0.after_commit(|| told.set(told.get() + names().len()));
    work.add("a").unwrap();
    work.add("b").unwrap();
    assert!(names().is_empty());
    let inner: Result<()> = work.0.nested(|tx| {
        settings().everything().delete(tx)?;
        Err(Error::other("no"))
    });
    assert!(inner.is_err());
    work.0.commit().unwrap();
    assert_eq!((names().len(), told.get()), (2, 2));

    // Undone by hand, and by dropping it. The next user of the session gets nothing of it.
    let work = Work(db.begin().unwrap());
    work.add("c").unwrap();
    work.0.rollback();
    let work = Work(db.begin().unwrap());
    work.0.after_commit(|| told.set(100));
    work.add("c").unwrap();
    drop(work);
    assert_eq!((names().len(), told.get()), (2, 2));
}
