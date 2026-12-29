//! Showing SQL instead of running it, which needs no server.

use queria_sqlserver::Error;
use queria_sqlserver::prelude::*;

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
    let shown = |sql: Result<queria_sqlserver::Statement>| sql.unwrap().to_string();
    let old = || jobs().filter(|j| j.runs > 3);
    assert_eq!(
        shown(old().update_sql(|j| [j.runs.set(j.runs + 1), j.code.set("x")])),
        "UPDATE t1 SET [runs] = t1.[runs] + @P1, [code] = @P2 FROM [jobs] AS t1 WHERE t1.[runs] > @P3\n\
         -- Int(1), Text(\"x\"), Int(3)"
    );
    assert_eq!(
        shown(old().returning(|j| j.id).delete_sql()),
        "DELETE t1 OUTPUT DELETED.[id] FROM [jobs] AS t1 WHERE t1.[runs] > @P1\n-- Int(3)"
    );
    assert_eq!(
        shown(old().returning(|j| (j.id, j.runs + 1)).update_sql(|j| [j.runs.set(0)])),
        "UPDATE t1 SET [runs] = @P1 OUTPUT INSERTED.[id], INSERTED.[runs] + @P2 \
         FROM [jobs] AS t1 WHERE t1.[runs] > @P3\n-- Int(0), Int(1), Int(3)"
    );
    // The mistakes that running it would report.
    assert!(matches!(jobs().delete_sql(), Err(Error::Unfiltered)));
    assert_eq!(shown(jobs().everything().delete_sql()), "DELETE t1 FROM [jobs] AS t1");
    assert!(old().update_sql(|_| []).unwrap_err().to_string().contains("sets no column"));
    let by_link = logs().filter(|l| l.id == 1).returning(|l| l.job().code).delete_sql();
    assert!(by_link.unwrap_err().to_string().contains("no links"));

    // Only some rows, without a word about the key.
    assert_eq!(
        shown(old().order_by(|j| j.id).take(5).update_sql(|j| [j.runs.set(0)])),
        "UPDATE t1 SET [runs] = @P3 FROM (SELECT TOP (@P1) t2.* FROM [jobs] t2 \
         WHERE t2.[runs] > @P2 ORDER BY t2.[id]) AS t1\n-- Int(5), Int(3), Int(0)"
    );
    assert_eq!(
        shown(logs().order_by(|l| l.job().code).skip(2).take(5).delete_sql()),
        "DELETE t1 FROM (SELECT t2.* FROM [logs] t2 \
         ORDER BY (SELECT t3.[code] FROM [jobs] t3 WHERE t3.[id] = t2.[job_id]) \
         OFFSET @P1 ROWS FETCH NEXT @P2 ROWS ONLY) AS t1\n-- Int(2), Int(5)"
    );

    let one = insert!(Job { code: "a" });
    assert_eq!(
        one.to_sql().unwrap()[0].to_string(),
        "INSERT INTO [jobs] ([code]) VALUES (@P1)\n-- Text(\"a\")"
    );
    let returned = one.clone().returning(|j| j.id).to_sql().unwrap();
    assert_eq!(returned[0].sql, "INSERT INTO [jobs] ([code]) OUTPUT INSERTED.[id] VALUES (@P1)");
    let ignored = one.or_ignore().to_sql().unwrap();
    assert_eq!(
        ignored[0].sql,
        "BEGIN TRY INSERT INTO [jobs] ([code]) VALUES (@P1) END TRY BEGIN CATCH \
         IF ERROR_NUMBER() NOT IN (2601, 2627) OR ERROR_PROCEDURE() IS NOT NULL \
         OR XACT_STATE() = -1 THROW; END CATCH"
    );
    // Any number of rows is one parameter.
    let three = insert!(Job { code } for code in ["a", "b", "c"]).to_sql().unwrap();
    assert_eq!(three.len(), 1);
    assert_eq!(
        three[0].sql,
        "INSERT INTO [jobs] ([code]) \
         SELECT c0 FROM OPENJSON(@P1) WITH (c0 NVARCHAR(MAX) '$[0]')"
    );
    assert_eq!(three[0].params.len(), 1);
    let many = insert!(Job { code: i.to_string() } for i in 0..2500).to_sql().unwrap();
    assert_eq!(many.len(), 3);
    assert!(insert!(Job { code } for code in [""; 0]).to_sql().unwrap().is_empty());

    let upsert = upsert!(Job { code, runs: 1 } for code in ["a", "b", "c"]);
    assert!(upsert.to_sql().unwrap_err().to_string().contains(".on("));
    let upsert = upsert.on(|j| j.code).to_sql().unwrap();
    assert_eq!(upsert.len(), 1);
    assert_eq!(
        upsert[0].to_string(),
        "MERGE INTO [jobs] WITH (HOLDLOCK) t1 USING (SELECT @P1 AS [code], @P2 AS [runs]) n \
         ON (t1.[code] = n.[code]) WHEN MATCHED THEN UPDATE SET [runs] = n.[runs] \
         WHEN NOT MATCHED THEN INSERT ([code], [runs]) VALUES (n.[code], n.[runs]); \
         IF @@ROWCOUNT > 1 THROW 50000, 'the upsert found several rows; it needs columns with a \
         unique key, which counts NULL too', 1;\n\
         -- Text(\"a\"), Int(1)\n-- and 2 more times with other values"
    );
}

#[test]
#[queries]
fn reads_show_their_sql() {
    let old = jobs().filter(|j| j.runs > 3);
    assert_eq!(
        old.count_sql().unwrap().sql,
        "SELECT COUNT_BIG(*) FROM [jobs] t1 WHERE t1.[runs] > @P1"
    );
    assert!(old.exists_sql().unwrap().sql.starts_with("SELECT CASE WHEN EXISTS (SELECT 1 FROM"));
    let codes = old.clone().select(|j| j.code).distinct();
    assert!(codes.count_sql().unwrap().sql.contains("SELECT DISTINCT"));
    assert!(codes.exists_sql().unwrap().sql.contains("SELECT DISTINCT"));
    let [parents, children] = old.clone().with_many(|j| j.logs()).to_sql().unwrap();
    assert!(parents.sql.contains("FROM [jobs] t1 WHERE"));
    assert!(children.sql.ends_with("WHERE t1.[job_id] IN (@P1)"), "{}", children.sql);

    let sql = |selected: Selected<i64>| selected.to_sql().unwrap().sql;
    let ids = || jobs().select(|j| j.id);
    assert_eq!(sql(ids().take(3)), "SELECT TOP (@P1) t1.[id] FROM [jobs] t1");
    assert_eq!(
        sql(ids().skip(3)),
        "SELECT t1.[id] FROM [jobs] t1 ORDER BY (SELECT NULL) OFFSET @P1 ROWS"
    );
    assert_eq!(
        logs()
            .join(jobs(), |l, j| l.job_id == j.id)
            .filter(|(l, _)| l.job().code != "")
            .select(|(l, _)| l.id)
            .for_update()
            .to_sql()
            .unwrap()
            .sql,
        "SELECT t1.[id] FROM [logs] t1 WITH (UPDLOCK, ROWLOCK) \
         LEFT JOIN [jobs] t3 WITH (UPDLOCK, ROWLOCK) ON t3.[id] = t1.[job_id] \
         JOIN [jobs] t2 WITH (UPDLOCK, ROWLOCK) ON t1.[job_id] = t2.[id] WHERE t3.[code] <> @P1"
    );

    let found = |statement: Result<queria_sqlserver::Statement>| {
        let text = statement.unwrap().to_string();
        text.split_once(" WHERE ").unwrap().1.to_owned()
    };
    let starts = jobs().filter(|j| j.code.starts_with("a[1]_%")).count_sql();
    assert_eq!(found(starts), "t1.[code] LIKE @P1\n-- Text(\"a[[]1][_][%]%\")");
    let ends = jobs().filter(|j| j.code.ends_with("a")).count_sql();
    assert!(found(ends).starts_with("CAST(t1.[code] AS NVARCHAR(MAX)) LIKE '%' + REPLACE("));

    // Few values are a parameter each, padded so that lists share statements. Many are one.
    let of = |count: i64| sql(jobs().filter(|j| j.id.is_in(0..count)).select(|j| j.id));
    assert!(of(3).ends_with(" WHERE t1.[id] IN (@P1, @P2, @P3, @P4)"), "{}", of(3));
    assert!(of(64).ends_with(", @P64)"));
    assert!(
        of(65).ends_with(" IN (SELECT v FROM OPENJSON(@P1) WITH (v BIGINT '$'))"),
        "{}",
        of(65)
    );
    assert_eq!(of(65), of(5000));
    let codes = |code: &str| {
        let list = (0..99).map(|i| format!("{code}{i}"));
        sql(jobs().filter(|j| j.code.is_in(list)).select(|j| j.id))
    };
    // The type decides whether an index can be used.
    assert!(codes("a").contains("(v VARCHAR(8000) '$')"));
    assert!(codes("ç").contains("(v NVARCHAR(4000) '$')"));
}
