use std::path::Path;
use std::process::{Command, Output};

fn queria(arguments: &[&str]) -> Output {
    let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/project");
    let program = env!("CARGO_BIN_EXE_queria");
    Command::new(program).args(arguments).current_dir(project).output().unwrap()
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
