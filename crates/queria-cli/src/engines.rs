//! The databases that can tell what a list of migrations makes.

#[cfg(any(feature = "trixdb", feature = "mysql"))]
use queria_mysql_dialect::Migration;
use queria_mysql_dialect::Schema;

use crate::Error;
use crate::config::SqlFile;

#[cfg(any(feature = "trixdb", feature = "mysql"))]
fn list(files: &[SqlFile]) -> Vec<(String, &str)> {
    let name = |path: &std::path::Path| {
        path.file_name().unwrap_or_default().to_string_lossy().into_owned()
    };
    files.iter().map(|(path, sql)| (name(path), sql.as_str())).collect()
}

/// Runs the migrations on a TrixDB in this process.
#[cfg(feature = "trixdb")]
pub fn trixdb(files: &[SqlFile], strict_mysql: bool) -> Result<Schema, Error> {
    let mut db = queria_trixdb::Db::in_memory()?;
    if strict_mysql {
        db = db.strict_mysql();
    }
    let files = list(files);
    let migrations: Vec<_> = files.iter().map(|(name, sql)| Migration { name, sql }).collect();
    if let Err(error) = db.migrate(&migrations) {
        let hint = if strict_mysql {
            "\n\nIf MySQL accepts this, use it instead of TrixDB: `docker = \"mysql:8.4\"` in \
             queria.toml"
        } else {
            ""
        };
        return Err(format!("{error}{hint}").into());
    }
    Ok(db.schema()?)
}

#[cfg(not(feature = "trixdb"))]
pub fn trixdb(_: &[SqlFile], _: bool) -> Result<Schema, Error> {
    Err("this program was built without TrixDB, so it needs --docker or --database".into())
}

#[cfg(not(feature = "mysql"))]
const NO_MYSQL: &str = "this needs MySQL support: cargo install queria-cli --features mysql";

#[cfg(not(feature = "mysql"))]
pub fn docker(_: &[SqlFile], _: &str) -> Result<Schema, Error> {
    Err(NO_MYSQL.into())
}

#[cfg(not(feature = "mysql"))]
pub fn server(_: &str) -> Result<Schema, Error> {
    Err(NO_MYSQL.into())
}

/// Runs the migrations on a new container, which is gone afterwards.
#[cfg(feature = "mysql")]
pub fn docker(files: &[SqlFile], image: &str) -> Result<Schema, Error> {
    use std::time::{Duration, Instant};

    use queria_mysql::Db;

    let container = Container::start(image)?;
    let url = format!("mysql://root@127.0.0.1:{}/queria", container.port()?);
    let files = list(files);
    let migrations: Vec<_> = files.iter().map(|(name, sql)| Migration { name, sql }).collect();
    let work = async {
        let db = Db::connect(&url)?;
        let start = Instant::now();
        // The server refuses connections until it is ready.
        while let Err(error) = queria_mysql::sql("SELECT 1").one::<i64>(&db).await {
            if start.elapsed() > Duration::from_secs(120) {
                return Err(format!("{image} didn't start within two minutes: {error}").into());
            }
            container.check_running()?;
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        db.migrate(&migrations).await?;
        let schema = db.schema().await?;
        db.close().await?;
        Ok(schema)
    };
    runtime()?.block_on(async {
        tokio::select! {
            result = work => result,
            // Returning removes the container.
            _ = tokio::signal::ctrl_c() => Err("stopped".into()),
        }
    })
}

/// Reads the schema of a server, changing nothing.
#[cfg(feature = "mysql")]
pub fn server(url: &str) -> Result<Schema, Error> {
    runtime()?.block_on(async {
        let db = queria_mysql::Db::connect(url)?;
        let schema = db.schema().await?;
        db.close().await?;
        Ok(schema)
    })
}

#[cfg(feature = "mysql")]
fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread().enable_all().build()
}

#[cfg(feature = "mysql")]
struct Container(String);

#[cfg(feature = "mysql")]
impl Container {
    fn start(image: &str) -> Result<Self, Error> {
        let id = docker_command(&[
            "run",
            "--rm",
            "--detach",
            "--label=queria-cli",
            "--env=MYSQL_ALLOW_EMPTY_PASSWORD=yes",
            "--env=MYSQL_DATABASE=queria",
            // Only reachable from this computer, on any free port.
            "--publish=127.0.0.1::3306",
            image,
        ])?;
        Ok(Container(id))
    }

    fn port(&self) -> Result<String, Error> {
        let address = docker_command(&["port", &self.0, "3306/tcp"])?;
        let port = address.lines().next().and_then(|line| line.rsplit(':').next());
        port.map(str::to_owned).ok_or_else(|| "docker gave the container no port".into())
    }

    fn check_running(&self) -> Result<(), Error> {
        match docker_command(&["inspect", "--format={{.State.Running}}", &self.0]) {
            Ok(running) if running == "true" => Ok(()),
            _ => Err("the container stopped; is it an image of MySQL?".into()),
        }
    }
}

#[cfg(feature = "mysql")]
impl Drop for Container {
    fn drop(&mut self) {
        if let Err(error) = docker_command(&["rm", "--force", "--volumes", &self.0]) {
            eprintln!("can't remove the container {}: {error}", self.0);
        }
    }
}

#[cfg(feature = "mysql")]
fn docker_command(arguments: &[&str]) -> Result<String, Error> {
    let output = std::process::Command::new("docker")
        .args(arguments)
        .output()
        .map_err(|e| format!("can't run docker: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        Err(format!("docker: {}", String::from_utf8_lossy(&output.stderr).trim()).into())
    }
}
