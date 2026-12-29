//! `queria generate` writes Rust structs for the tables that SQL migrations make, and
//! `queria check` tells whether they are up to date. It runs the migrations on a real
//! database and asks that what it has, so nothing here reads SQL.

mod config;
mod engines;
mod generate;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use config::{Config, Engine};

const HELP: &str = "\
Writes Rust structs for the tables that your SQL migrations make.

queria generate    writes the file
queria check       fails if the file isn't up to date, for CI

For TrixDB, MySQL and SQLite, the migrations run inside this program (on TrixDB for MySQL), and
for Postgres, SQL Server and Oracle on a container. To choose another database:
  --docker <image>     on a new container, such as mysql:8.4, removed afterwards
  --server <url>       on a new database of a server, dropped afterwards; for Oracle, a new user
  --database <url>     doesn't run them, but reads a database as it is; the file of an SQLite one

  --config <file>      instead of queria.toml, where everything is optional:

    migrations = \"migrations\"          # files named V1__name.sql
    output = \"src/schema.rs\"
    docker = \"mysql:8.4\"               # as --docker
    tables = [\"meters\", \"changes\"]     # only these
    derive = [\"serde::Serialize\"]      # for every struct
    not-null = [\"active_meters.id\"]    # never NULL, though the database doesn't say so
    [types]
    \"changes.state\" = \"crate::State\"   # your own type for a column";

/// Where the migrations of an app run whose database needs a server, unless another place is
/// chosen.
fn usual_image(engine: Engine) -> Option<&'static str> {
    match engine {
        Engine::Postgres => Some("postgres:18"),
        Engine::SqlServer => Some("mcr.microsoft.com/mssql/server:2022-latest"),
        Engine::Oracle => Some("gvenzl/oracle-free:23-slim-faststart"),
        Engine::TrixDb | Engine::MySql | Engine::Sqlite => None,
    }
}

pub type Error = Box<dyn std::error::Error>;

fn main() -> ExitCode {
    match run(std::env::args().skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run(mut arguments: impl Iterator<Item = String>) -> Result<(), Error> {
    let check = match arguments.next().as_deref() {
        Some("generate") => false,
        Some("check") => true,
        Some("help" | "--help" | "-h") | None => {
            println!("{HELP}");
            return Ok(());
        }
        Some(other) => return Err(format!("unknown command `{other}`\n\n{HELP}").into()),
    };
    let mut path = PathBuf::from("queria.toml");
    let (mut docker, mut server, mut database) = (None, None, None);
    while let Some(option) = arguments.next() {
        let value = arguments.next().ok_or_else(|| format!("{option} needs a value"))?;
        match option.as_str() {
            "--config" => {
                path = value.into();
                if !path.exists() {
                    return Err(format!("{} doesn't exist", path.display()).into());
                }
            }
            "--docker" => docker = Some(value),
            "--server" => server = Some(value),
            "--database" => database = Some(value),
            other => return Err(format!("unknown option `{other}`\n\n{HELP}").into()),
        }
    }

    let mut config = Config::read(&path)?;
    let files = config.sql_files()?;
    let engine = config.engine;
    if [&docker, &server, &database].into_iter().flatten().count() > 1 {
        return Err("choose one of --docker, --server and --database".into());
    }
    let schema = match (&database, &server, docker.or(config.docker.take()), usual_image(engine)) {
        (Some(url), ..) => engines::read(engine, url)?,
        (_, Some(url), ..) => engines::server(engine, &files, url)?,
        (_, _, Some(image), _) => engines::docker(engine, &files, &image)?,
        (_, _, None, Some(image)) => {
            eprintln!("running the migrations on {image} in Docker");
            engines::docker(engine, &files, image).map_err(|e| {
                format!("{e}\n\nWithout Docker, use a server you have: --server <url>")
            })?
        }
        (_, _, None, None) if engine == Engine::Sqlite => engines::sqlite(&files)?,
        // Its extra types would be of no use to a program for MySQL.
        (_, _, None, None) => engines::trixdb(&files, engine == Engine::MySql)?,
    };
    let code = format(generate::generate(&schema, &config.options)?);
    let output = &config.output;
    let current = std::fs::read_to_string(output).unwrap_or_default();
    if check {
        if same_code(&current, &code) {
            return Ok(());
        }
        let message = "isn't up to date with the migrations; run `queria generate`";
        return Err(format!("{} {message}", output.display()).into());
    }
    if same_code(&current, &code) {
        // Keeps its time, so that Cargo doesn't compile everything again.
        println!("{} is up to date", output.display());
        return Ok(());
    }
    write(output, &code).map_err(|e| format!("can't write {}: {e}", output.display()))?;
    println!("wrote {}", output.display());
    Ok(())
}

fn write(path: &Path, code: &str) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(path, code)
}

/// Whether the difference is only in how `rustfmt` broke the lines.
fn same_code(a: &str, b: &str) -> bool {
    let code = |text: &str| -> String {
        text.chars().filter(|c| !c.is_whitespace() && *c != ',').collect()
    };
    code(a) == code(b)
}

/// As the project's `cargo fmt` would, so that it finds nothing to change.
fn format(code: String) -> String {
    let run = || -> std::io::Result<Option<String>> {
        let mut rustfmt = Command::new("rustfmt")
            .args(["--edition", "2024"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        rustfmt.stdin.take().expect("it is piped").write_all(code.as_bytes())?;
        let output = rustfmt.wait_with_output()?;
        Ok(String::from_utf8(output.stdout).ok().filter(|_| output.status.success()))
    };
    match run() {
        Ok(Some(formatted)) => formatted,
        _ => code,
    }
}
