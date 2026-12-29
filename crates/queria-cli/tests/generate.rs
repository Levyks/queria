use std::path::Path;
use std::process::{Command, Output};

fn queria_in(project: &str, arguments: &[&str]) -> Output {
    let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join(project);
    let program = env!("CARGO_BIN_EXE_queria");
    Command::new(program).args(arguments).current_dir(project).output().unwrap()
}

fn queria(arguments: &[&str]) -> Output {
    queria_in("project", arguments)
}

fn passes(output: &Output) {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

/// `queria-mysql/tests/generated.rs` compiles that file.
#[test]
#[cfg(feature = "trixdb")]
fn trixdb_makes_the_file() {
    passes(&queria(&["check"]));
}

/// Needs Docker, so it runs with `cargo test -p queria-cli --features mysql -- --ignored`.
#[test]
#[ignore = "needs Docker"]
#[cfg(feature = "mysql")]
fn mysql_makes_the_same_file() {
    passes(&queria(&["check", "--docker", "mysql:8.4"]));
}

/// `queria-postgres/tests/generated.rs` compiles that file. This needs a server, as its other
/// tests do.
#[test]
#[cfg(feature = "postgres")]
fn postgres_makes_the_file() {
    let url = std::env::var("QUERIA_POSTGRES_URL").expect("QUERIA_POSTGRES_URL");
    passes(&queria_in("postgres", &["check", "--server", &url]));
    // A mistake in a migration leaves no database behind.
    let project = Path::new(env!("CARGO_TARGET_TMPDIR")).join("mistake");
    let write = |path: &str, text: &str| {
        let path = project.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("Cargo.toml", "[dependencies]\nqueria-postgres = \"0.3\"\n");
    write("migrations/V1__a.sql", "CREATE TABLE a (\n  id nothing\n);");
    let program = env!("CARGO_BIN_EXE_queria");
    let check = ["check", "--server", &url];
    let output = Command::new(program).args(check).current_dir(&project).output().unwrap();
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("`V1__a.sql`, line 2: type \"nothing\" does not exist"), "{error}");
    assert!(!error.contains("can't drop"), "{error}");
}

/// `queria-sqlserver/tests/generated.rs` compiles that file. This needs a server, as its other
/// tests do.
#[test]
#[cfg(feature = "sqlserver")]
fn sqlserver_makes_the_file() {
    let url = std::env::var("QUERIA_SQLSERVER_URL").expect("QUERIA_SQLSERVER_URL");
    passes(&queria_in("sqlserver", &["check", "--server", &url]));
    // A mistake in a migration leaves no database behind.
    let project = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sqlserver");
    let write = |path: &str, text: &str| {
        let path = project.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("Cargo.toml", "[dependencies]\nqueria-sqlserver = \"0.3\"\n");
    write("migrations/V1__a.sql", "SELECT 1;\nGO\nCREATE TABLE a (\n  id INT nothing\n);");
    let run = |arguments: &[&str]| {
        let mut program = Command::new(env!("CARGO_BIN_EXE_queria"));
        program.args(arguments).current_dir(&project).env_remove("ACCEPT_EULA");
        String::from_utf8(program.output().unwrap().stderr).unwrap()
    };
    let error = run(&["check", "--server", &url]);
    assert!(error.contains("`V1__a.sql`, line 4: Incorrect syntax near 'nothing'"), "{error}");
    assert!(!error.contains("can't drop"), "{error}");
    // The license is for people to accept.
    assert!(run(&["check"]).contains("ACCEPT_EULA=Y"));
}

/// Set `ACCEPT_EULA=Y` if you accept Microsoft's license.
#[test]
#[ignore = "needs Docker"]
#[cfg(feature = "sqlserver")]
fn sqlserver_makes_the_same_file_in_docker() {
    passes(&queria_in("sqlserver", &["check"]));
}

/// `queria-oracle/tests/generated.rs` compiles that file. This needs a server, as its other
/// tests do.
#[test]
#[cfg(feature = "oracle")]
fn oracle_makes_the_file() {
    let url = std::env::var("QUERIA_ORACLE_URL").expect("QUERIA_ORACLE_URL");
    let old = oracle_version(&url).starts_with("11.");
    let project = if old { "oracle_11g" } else { "oracle" };
    passes(&queria_in(project, &["check", "--server", &url]));
    let project = Path::new(env!("CARGO_TARGET_TMPDIR")).join("oracle_mistake");
    let write = |path: &str, text: &str| {
        let path = project.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("Cargo.toml", "[dependencies]\nqueria-oracle = \"0.3\"\n");
    write("migrations/V1__a.sql", "CREATE TABLE a (\n  id nothing\n);");
    let program = env!("CARGO_BIN_EXE_queria");
    let check = ["check", "--server", &url];
    let output = Command::new(program).args(check).current_dir(&project).output().unwrap();
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("`V1__a.sql`, line 2: ORA-00902"), "{error}");
    assert!(!error.contains("can't drop"), "{error}");
}

#[cfg(feature = "oracle")]
fn oracle_version(url: &str) -> String {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let db = queria_oracle::Db::connect(url).unwrap();
        let version = "SELECT version FROM product_component_version WHERE ROWNUM = 1";
        queria_oracle::sql(version).one(&db).await.unwrap()
    })
}

/// Set `QUERIA_ORACLE_IMAGE` to try another version.
#[test]
#[ignore = "needs Docker"]
#[cfg(feature = "oracle")]
fn oracle_makes_the_same_file_in_docker() {
    let image = std::env::var("QUERIA_ORACLE_IMAGE");
    let image = image.unwrap_or("gvenzl/oracle-free:23-slim-faststart".to_owned());
    passes(&queria_in("oracle", &["check", "--docker", &image]));
}

/// `queria-sqlite/tests/generated.rs` compiles that file.
#[test]
#[cfg(feature = "sqlite")]
fn sqlite_makes_the_file() {
    passes(&queria_in("sqlite", &["check"]));
    let error = |arguments: &[&str]| {
        let output = queria_in("sqlite", arguments);
        assert!(!output.status.success());
        String::from_utf8(output.stderr).unwrap()
    };
    assert!(error(&["check", "--docker", "x"]).contains("leave the option out"));

    // The same from a file, which stays as it is.
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("read.sqlite");
    let text = path.to_str().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(error(&["check", "--database", text]).contains("unable to open database file"));
    assert!(!path.exists());
    let connection = queria_sqlite::rusqlite::Connection::open(&path).unwrap();
    for file in ["V1__first.sql", "V2__changes.sql"] {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/sqlite/migrations");
        connection.execute_batch(&std::fs::read_to_string(folder.join(file)).unwrap()).unwrap();
    }
    drop(connection);
    let before = std::fs::read(&path).unwrap();
    passes(&queria_in("sqlite", &["check", "--database", text]));
    assert!(before == std::fs::read(&path).unwrap());
}

/// Set `QUERIA_POSTGRES_IMAGE` to try another version.
#[test]
#[ignore = "needs Docker"]
#[cfg(feature = "postgres")]
fn postgres_makes_the_same_file_in_docker() {
    let image = std::env::var("QUERIA_POSTGRES_IMAGE").unwrap_or("postgres:18".to_owned());
    passes(&queria_in("postgres", &["check", "--docker", &image]));
}

#[test]
fn mistakes_are_explained() {
    let error = |arguments: &[&str]| {
        let output = queria(arguments);
        assert!(!output.status.success());
        String::from_utf8(output.stderr).unwrap()
    };
    assert!(error(&["make"]).contains("unknown command `make`"));
    assert!(error(&["check", "--config", "no.toml"]).contains("no.toml doesn't exist"));
    assert!(error(&["check", "--docker"]).contains("--docker needs a value"));
    let both = ["check", "--docker", "a", "--database", "b"];
    assert!(error(&both).contains("choose one of"));
}

#[test]
#[cfg(feature = "trixdb")]
fn stale_files_and_mysql_only_mistakes_fail() {
    let project = Path::new(env!("CARGO_TARGET_TMPDIR")).join("stale");
    let write = |path: &str, text: &str| {
        let path = project.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let run = |command: &str| {
        let program = env!("CARGO_BIN_EXE_queria");
        Command::new(program).arg(command).current_dir(&project).output().unwrap()
    };
    write("Cargo.toml", "[dependencies]\nqueria-mysql = \"0.1\"\n");
    write("src/schema.rs", "");
    write("queria.toml", "");
    write("migrations/V1__a.sql", "CREATE TABLE a (id INT PRIMARY KEY);");
    let stale = run("check");
    assert!(String::from_utf8_lossy(&stale.stderr).contains("run `queria generate`"));
    passes(&run("generate"));
    passes(&run("check"));

    write("queria.toml", "[types]\n\"a.idd\" = \"crate::Id\"\n");
    let typo = run("check");
    assert!(String::from_utf8_lossy(&typo.stderr).contains("column `a.idd`"));

    write("queria.toml", "");
    write("migrations/V1__a.sql", "CREATE TABLE a (id UUID PRIMARY KEY);");
    let extension = run("check");
    assert!(String::from_utf8_lossy(&extension.stderr).contains("`V1__a.sql`, statement 1"));
}
