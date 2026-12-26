//! Showing SQL instead of running it, which needs no server.

use queria_postgres::Error;
use queria_postgres::prelude::*;

#[table("jobs")]
#[derive(Clone, Debug, PartialEq)]
struct Job {
    #[key]
    #[generated]
    id: i64,
    code: String,
    #[default]
    runs: i64,
}

#[table("logs")]
#[derive(Clone, Debug, PartialEq)]
struct Log {
    #[key]
    id: i64,
    #[belongs_to(Job)]
    job_id: i64,
    text: String,
}

#[test]
#[queries]
fn writes_show_their_sql() {
    let shown = |sql: Result<queria_postgres::Statement>| sql.unwrap().to_string();
    let old = || jobs().filter(|j| j.runs > 3);
    assert_eq!(
        shown(old().update_sql(|j| [j.runs.set(j.runs + 1), j.code.set("x")])),
        r#"UPDATE "jobs" AS t1 SET "runs" = t1."runs" + $1, "code" = $2 WHERE t1."runs" > $3
-- Int(1), Text("x"), Int(3)"#
    );
    assert_eq!(
        shown(old().returning(|j| j.id).delete_sql()),
        "DELETE FROM \"jobs\" AS t1 WHERE t1.\"runs\" > $1 RETURNING t1.\"id\"\n-- Int(3)"
    );
    assert!(shown(old().returning(|j| j.id).update_sql(|j| [j.runs.set(0)])).contains("RETURNING"));
    // The mistakes that running it would report.
    assert!(matches!(jobs().delete_sql(), Err(Error::Unfiltered)));
    assert_eq!(shown(jobs().everything().delete_sql()), "DELETE FROM \"jobs\" AS t1");
    assert!(old().update_sql(|_| []).unwrap_err().to_string().contains("sets no column"));

    let one = insert!(Job { code: "a" });
    assert_eq!(
        one.to_sql().unwrap()[0].to_string(),
        "INSERT INTO \"jobs\" (\"code\") VALUES ($1)\n-- Text(\"a\")"
    );
    let ignored = one.clone().or_ignore().to_sql().unwrap();
    assert!(ignored[0].sql.ends_with(" ON CONFLICT DO NOTHING"));
    assert!(one.returning(|j| j.id).to_sql().unwrap()[0].sql.ends_with(" RETURNING t1.\"id\""));
    let three = insert!(Job { code } for code in ["a", "b", "c"]).to_sql().unwrap();
    assert_eq!(three.iter().map(|s| s.params.len()).collect::<Vec<_>>(), [2, 1]);
    assert!(insert!(Job { code } for code in [""; 0]).to_sql().unwrap().is_empty());

    let upsert = upsert!(Job { code, runs: 1 } for code in ["a", "b", "c"]);
    assert!(upsert.to_sql().unwrap_err().to_string().contains(".on("));
    let upsert = upsert.on(|j| j.code).to_sql().unwrap();
    assert_eq!(upsert.len(), 1);
    assert_eq!(
        upsert[0].to_string(),
        r#"INSERT INTO "jobs" ("code", "runs") VALUES ($1, $2) ON CONFLICT ("code") DO UPDATE SET "runs" = EXCLUDED."runs"
-- Text("a"), Int(1)
-- and 2 more times with other values"#
    );
}

#[test]
#[queries]
fn reads_show_their_sql() {
    let old = jobs().filter(|j| j.runs > 3);
    assert_eq!(
        old.count_sql().unwrap().sql,
        "SELECT COUNT(*) FROM \"jobs\" t1 WHERE t1.\"runs\" > $1"
    );
    assert!(old.exists_sql().unwrap().sql.starts_with("SELECT EXISTS (SELECT 1 FROM"));
    let codes = old.clone().select(|j| j.code).distinct();
    assert!(codes.count_sql().unwrap().sql.contains("SELECT DISTINCT"));
    assert!(codes.exists_sql().unwrap().sql.contains("SELECT DISTINCT"));
    let [parents, children] = old.with_many(|j| j.logs()).to_sql().unwrap();
    assert!(parents.sql.contains("FROM \"jobs\" t1 WHERE"));
    assert!(children.sql.ends_with("WHERE t1.\"job_id\" = ANY($1)"), "{}", children.sql);
}
