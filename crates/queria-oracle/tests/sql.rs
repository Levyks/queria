//! Showing SQL instead of running it, which needs no server.

use queria_oracle::prelude::*;
use queria_oracle::{Error, Kind};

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
    let shown = |sql: Result<queria_oracle::Statement>| sql.unwrap().to_string();
    let old = || jobs().filter(|j| j.runs > 3);
    assert_eq!(
        shown(old().update_sql(|j| [j.runs.set(j.runs + 1), j.code.set("x")])),
        r#"UPDATE "JOBS" t1 SET "RUNS" = t1."RUNS" + :1, "CODE" = :2 WHERE t1."RUNS" > :3
-- Int(1), Text("x"), Int(3)"#
    );
    assert_eq!(
        shown(old().returning(|j| j.id).delete_sql()),
        "DELETE FROM \"JOBS\" t1 WHERE t1.\"RUNS\" > :1 RETURNING t1.\"ID\" INTO :2\n-- Int(3)"
    );
    assert!(shown(old().returning(|j| j.id).update_sql(|j| [j.runs.set(0)])).contains("RETURNING"));
    // The mistakes that running it would report.
    assert!(matches!(jobs().delete_sql(), Err(Error::Unfiltered)));
    assert_eq!(shown(jobs().everything().delete_sql()), "DELETE FROM \"JOBS\" t1");
    assert!(old().update_sql(|_| []).unwrap_err().to_string().contains("sets no column"));

    let one = insert!(Job { code: "a" });
    assert_eq!(
        one.to_sql().unwrap()[0].to_string(),
        "INSERT INTO \"JOBS\" (\"CODE\") VALUES (:1)\n-- Text(\"a\")"
    );
    let returning = one.clone().returning(|j| j.id).to_sql().unwrap();
    assert!(returning[0].sql.ends_with(" RETURNING t1.\"ID\" INTO :2"), "{}", returning[0].sql);
    assert_eq!(returning[0].outputs, [Kind::Int]);
    let error = one.returning(|j| twice(j.id)).to_sql().unwrap_err().to_string();
    assert!(error.contains("has to know the types"), "{error}");
    let ignored = insert!(Log { id: 1, job_id: 2, text: "a" }).or_ignore().to_sql().unwrap();
    assert_eq!(
        ignored[0].sql,
        "MERGE INTO \"LOGS\" t1 USING (SELECT CAST(:1 AS NUMBER) AS \"ID\", \
         CAST(:2 AS NUMBER) AS \"JOB_ID\", :3 AS \"TEXT\" FROM DUAL) n ON (t1.\"ID\" = n.\"ID\") \
         WHEN NOT MATCHED THEN INSERT (\"ID\", \"JOB_ID\", \"TEXT\") \
         VALUES (n.\"ID\", n.\"JOB_ID\", n.\"TEXT\")"
    );
    let three = insert!(Job { code } for code in ["a", "b", "c"]).to_sql().unwrap();
    assert_eq!((three.len(), three[0].repeat.len()), (1, 2));
    assert!(insert!(Job { code } for code in ["x"; 0]).to_sql().unwrap().is_empty());

    let upsert = upsert!(Job { code, runs: 1 } for code in ["a", "b", "c"]);
    assert!(upsert.to_sql().unwrap_err().to_string().contains(".on("));
    let upsert = upsert.on(|j| j.code).to_sql().unwrap();
    assert_eq!(upsert.len(), 1);
    assert_eq!(
        upsert[0].to_string(),
        r#"MERGE INTO "JOBS" t1 USING (SELECT :1 AS "CODE", CAST(:2 AS NUMBER) AS "RUNS" FROM DUAL) n ON (t1."CODE" = n."CODE") WHEN MATCHED THEN UPDATE SET "RUNS" = n."RUNS" WHEN NOT MATCHED THEN INSERT ("CODE", "RUNS") VALUES (n."CODE", n."RUNS")
-- Text("a"), Int(1)
-- and 2 more times with other values"#
    );
}

sql_fn! {
    fn twice(a: i64) -> i64 = "{0} * 2";
}

#[test]
#[queries]
fn reads_show_their_sql() {
    let old = jobs().filter(|j| j.runs > 3);
    assert_eq!(
        old.count_sql().unwrap().sql,
        "SELECT COUNT(*) FROM \"JOBS\" t1 WHERE t1.\"RUNS\" > :1"
    );
    assert_eq!(
        old.exists_sql().unwrap().sql,
        "SELECT CASE WHEN EXISTS (SELECT 1 FROM \"JOBS\" t1 WHERE t1.\"RUNS\" > :1) \
         THEN 1 ELSE 0 END FROM DUAL"
    );
    let codes = old.clone().select(|j| j.code).distinct();
    assert!(codes.count_sql().unwrap().sql.contains("SELECT DISTINCT"));
    let [parents, children] = old.with_many(|j| j.logs()).to_sql().unwrap();
    assert!(parents.sql.contains("FROM \"JOBS\" t1 WHERE"));
    assert!(children.sql.contains("t1.\"JOB_ID\" IN ("), "{}", children.sql);

    let sliced = jobs().filter(|j| j.code.contains("a_")).order_by(|j| j.id).skip(5).take(10);
    assert_eq!(
        sliced.clone().select(|j| j.id).to_sql().unwrap().sql,
        "SELECT t1.\"ID\" FROM \"JOBS\" t1 WHERE t1.\"CODE\" LIKE :1 ESCAPE '\\' \
         ORDER BY t1.\"ID\" OFFSET :2 ROWS FETCH NEXT :3 ROWS ONLY"
    );
    assert_eq!(
        sliced.select(|j| j.id).for_update().to_sql().unwrap().sql,
        "SELECT t1.\"ID\" FROM \"JOBS\" t1 WHERE t1.\"CODE\" LIKE :1 ESCAPE '\\' \
         AND (t1.\"ID\") IN (SELECT t2.\"ID\" FROM \"JOBS\" t2 \
         WHERE t2.\"CODE\" LIKE :1 ESCAPE '\\' ORDER BY t2.\"ID\" \
         OFFSET :2 ROWS FETCH NEXT :3 ROWS ONLY) ORDER BY t1.\"ID\" FOR UPDATE"
    );
    let many = jobs().filter(|j| j.id.is_in(0..1001)).select(|j| j.id).to_sql().unwrap();
    assert!(many.sql.ends_with(
        "IN (SELECT v FROM JSON_TABLE(:1, '$[*]' ERROR ON ERROR COLUMNS (v NUMBER PATH '$')))"
    ));
}
