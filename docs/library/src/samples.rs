//! The queries on the site's home page. What is between the marks is shown there, with the call
//! that runs it, next to the SQL that `check` compares with the recorded one.

use queria_sqlite::prelude::*;
use queria_sqlite::{Insert, Statement};

#[allow(dead_code)]
pub mod schema;
use schema::*;

#[derive(Clone, Copy, Debug, PartialEq, SqlEnum)]
#[sql(rename_all = "lowercase")]
pub enum LoanState {
    Out,
    Returned,
    Lost,
}

/// A mistake here would be on the site, so the SQL of each database is in a file. Run the tests
/// with `RECORD=1` to write it again.
pub fn check(database: &str) {
    let mut text = String::new();
    let mut add = |name: &str, statements: Vec<Statement>| {
        text.push_str(&format!("== {name}\n"));
        statements.iter().for_each(|s| text.push_str(&format!("{s}\n")));
    };
    add("search", vec![search(Some("Sea"), true).to_sql().unwrap()]);
    add("shelf", vec![shelf().to_sql().unwrap()]);
    add("busy", vec![busy().to_sql().unwrap()]);
    add("arrivals", arrivals(3, &["Emma", "Persuasion"]).to_sql().unwrap());
    add("renew", vec![renew("Ana").unwrap()]);
    compare(&format!("{database}.txt"), &text);
}

pub fn compare(file: &str, text: &str) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/library/recorded");
    let path = path.join(file);
    if std::env::var_os("RECORD").is_some() {
        std::fs::write(&path, text).unwrap();
    }
    let recorded = std::fs::read_to_string(&path).unwrap_or_default().replace("\r\n", "\n");
    assert_eq!(text, recorded, "{file} is not up to date: run this with RECORD=1");
}

#[queries]
mod shown {
    use super::*;

    #[rustfmt::skip]
    pub fn search(title: Option<&str>, only_free: bool) -> Query<Books> {
        // [search] .to_vec(db)
        let mut found = books().filter(|b| b.year >= 1900 || b.year.is_null());
        if let Some(title) = title {
            found = found.filter(|b| b.title.contains(title));
        }
        if only_free {
            found = found.filter(|b| !b.loans().any(|l| l.state == LoanState::Out));
        }
        found.order_by(|b| b.title).take(20)
        // [end]
    }

    #[rustfmt::skip]
    pub fn shelf() -> Selected<Shelf> {
        // [shelf] .to_vec(db)
        books()
            .filter(|b| b.author().country == "Brazil")
            .select(|b| row!(Shelf {
                b.title,
                author: b.author().name,
                out: b.loans().filter(|l| l.state == LoanState::Out).count(),
            }))
        // [end]
    }

    #[rustfmt::skip]
    pub fn busy() -> Selected<Busy> {
        // [busy] .to_vec(db)
        loans()
            .filter(|l| l.state == LoanState::Out)
            .group_by(|l| l.reader)
            .having(|g| g.count() >= 2)
            .select(|g| row!(Busy {
                reader: g.key,
                books: g.count(),
                next: g.min(|l| l.due),
            }))
        // [end]
    }

    #[rustfmt::skip]
    pub fn arrivals(author_id: i64, titles: &[&str]) -> Insert<Books> {
        // [arrivals] .run(db)
        insert!(Book { title: *title, author_id, copies: 2 } for title in titles)
        // [end]
    }

    #[rustfmt::skip]
    pub fn renew(reader: &str) -> Result<Statement> {
        // [renew] update
        loans()
            .filter(|l| l.reader == reader && l.state == LoanState::Out)
            .update_sql(|l| set!(l {
                due: l.due.add_days(14),
                renewals: l.renewals + 1,
            }))
        // [end]
    }
}
pub use shown::*;
