//! The SQL that the site's home page shows, and what it finds. See `docs/library`.

use std::fmt::Debug;

use jiff::civil::date;
use queria_sqlite::prelude::*;
use queria_sqlite::{Value, test};

#[path = "../../../docs/library/src/samples.rs"]
mod samples;
use samples::schema::*;
use samples::{LoanState, arrivals, busy, renew, search, shelf};

#[test]
fn recorded_sql(_: Db) {
    samples::check("sqlite");
}

#[test(MIGRATIONS)]
fn recorded_results(db: Db) {
    let people = [("Machado de Assis", "Brazil"), ("Clarice Lispector", "Brazil")];
    let people = people.iter().chain(&[("Jane Austen", "England"), ("Iris Murdoch", "Ireland")]);
    insert!(Author { name: p.0, country: p.1 } for p in people).run(&db).unwrap();
    let list = [
        ("Dom Casmurro", 1, 1899),
        ("The Hour of the Star", 2, 1977),
        ("The Besieged City", 2, 1949),
        ("The Sea, the Sea", 4, 1978),
        ("The Unicorn", 4, 1963),
    ];
    insert!(Book { title: b.0, author_id: b.1, year: b.2 } for b in list).run(&db).unwrap();
    let lent = [(1, "Ana", 12), (2, "Ana", 5), (3, "Rui", 8), (5, "Rui", 20), (5, "Eva", 9)];
    insert!(Loan { book_id: l.0, reader: l.1, due: date(2027, 1, l.2) } for l in lent)
        .run(&db)
        .unwrap();
    loans()
        .filter(|l| l.reader.eq("Eva"))
        .update(&db, |l| set!(l { state: LoanState::Returned }))
        .unwrap();

    let mut text = String::new();
    let mut add = |name: &str, rows: Vec<String>| {
        text.push_str(&format!("== {name}\n"));
        rows.iter().for_each(|row| text.push_str(&format!("{row}\n")));
    };
    fn all<T: Debug>(rows: Vec<T>) -> Vec<String> {
        rows.iter().map(|row| format!("{row:?}")).collect()
    }
    add("search", all(search(Some("Sea"), true).to_vec(&db).unwrap()));
    add("shelf", all(shelf().to_vec(&db).unwrap()));
    add("busy", all(busy().to_vec(&db).unwrap()));
    add("arrivals", vec![arrivals(3, &["Emma", "Persuasion"]).run(&db).unwrap().to_string()]);
    // The sample only makes the statement, so here it runs as handwritten SQL.
    let renewed = renew("Ana").unwrap();
    let run = renewed.params.iter().fold(sql(renewed.sql.clone()), |run, param| match param {
        Value::Int(number) => run.bind(*number),
        Value::Text(text) => run.bind(text.as_str()),
        other => panic!("{other:?}"),
    });
    add("renew", vec![run.execute(&db).unwrap().to_string()]);
    assert_eq!(loans().filter(|l| l.due.eq(date(2027, 1, 19))).count(&db).unwrap(), 1);
    samples::compare("results.txt", &text);
}
