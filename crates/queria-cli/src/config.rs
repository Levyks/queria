//! `queria.toml`.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use crate::{Error, generate};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct File {
    /// The folder with `V1__name.sql` files.
    #[serde(default = "migrations")]
    migrations: PathBuf,
    /// The Rust file to write.
    #[serde(default = "output")]
    output: PathBuf,
    /// An image to run the migrations on, instead of TrixDB.
    docker: Option<String>,
    #[serde(default)]
    tables: Vec<String>,
    #[serde(default)]
    derive: Vec<String>,
    #[serde(default)]
    types: BTreeMap<String, String>,
    #[serde(default)]
    not_null: Vec<String>,
}

fn migrations() -> PathBuf {
    "migrations".into()
}

fn output() -> PathBuf {
    "src/schema.rs".into()
}

#[derive(Debug)]
pub struct Config {
    pub migrations: PathBuf,
    pub output: PathBuf,
    pub docker: Option<String>,
    pub engine: Engine,
    pub options: generate::Options,
}

/// The database that the app uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    TrixDb,
    MySql,
    Postgres,
    Oracle,
    Sqlite,
    SqlServer,
}

/// One migration file: its path and its contents.
pub type SqlFile = (PathBuf, String);

impl Config {
    pub fn read(path: &Path) -> Result<Self, Error> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            // Everything in it has a default.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("can't read {}: {e}", path.display()).into()),
        };
        let file: File = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        let folder = path.parent().unwrap_or(Path::new(""));
        let (engine, adapter) = adapter(folder)?;
        Ok(Config {
            migrations: folder.join(file.migrations),
            output: folder.join(file.output),
            docker: file.docker,
            engine,
            options: generate::Options {
                adapter,
                tables: file.tables,
                types: file.types,
                derive: file.derive,
                not_null: file.not_null,
                migrations: Vec::new(),
            },
        })
    }

    /// Reads the migrations, and tells the generated code where they are.
    pub fn sql_files(&mut self) -> Result<Vec<SqlFile>, Error> {
        let folder = &self.migrations;
        let failed = |e| format!("can't read {}: {e}", folder.display());
        let mut files = Vec::new();
        for entry in std::fs::read_dir(folder).map_err(failed)? {
            let path = entry.map_err(failed)?.path();
            if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("sql")) {
                let sql = std::fs::read_to_string(&path).map_err(failed)?;
                files.push((path, sql));
            }
        }
        if files.is_empty() {
            return Err(format!("{} has no .sql files", folder.display()).into());
        }
        files.sort();
        let from = self.output.parent().unwrap_or(Path::new(""));
        self.options.migrations = files.iter().map(|(path, _)| relative(from, path)).collect();
        Ok(files)
    }
}

/// `src` and `migrations/V1__a.sql` to `../migrations/V1__a.sql`.
fn relative(from: &Path, to: &Path) -> String {
    let parts = |path: &Path| -> Vec<String> {
        let mut parts = Vec::new();
        for part in path.components() {
            match part {
                Component::CurDir => {}
                Component::ParentDir if parts.last().is_some_and(|p| p != "..") => {
                    parts.pop();
                }
                other => parts.push(other.as_os_str().to_string_lossy().into_owned()),
            }
        }
        parts
    };
    let (from, to) = (parts(from), parts(to));
    let same = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let up = std::iter::repeat_n("..".to_owned(), from.len() - same);
    up.chain(to[same..].iter().cloned()).collect::<Vec<_>>().join("/")
}

/// The adapter among the dependencies, by the name the code uses for it.
fn adapter(folder: &Path) -> Result<(Engine, String), Error> {
    let start = std::env::current_dir()?.join(folder);
    let manifest = start.ancestors().map(|dir| dir.join("Cargo.toml")).find(|path| path.exists());
    let manifest = manifest.ok_or("there is no Cargo.toml here or above")?;
    let text = std::fs::read_to_string(&manifest)?;
    let table: toml::Table = text.parse().map_err(|e| format!("{}: {e}", manifest.display()))?;
    let dependencies = table.get("dependencies").and_then(|d| d.as_table());
    let found = dependencies.into_iter().flatten().find_map(|(name, value)| {
        let engine = match value.get("package").and_then(|p| p.as_str()).unwrap_or(name) {
            "queria-trixdb" => Engine::TrixDb,
            "queria-mysql" => Engine::MySql,
            "queria-postgres" => Engine::Postgres,
            "queria-oracle" => Engine::Oracle,
            "queria-sqlite" => Engine::Sqlite,
            "queria-sqlserver" => Engine::SqlServer,
            _ => return None,
        };
        Some((engine, name.replace('-', "_")))
    });
    match found {
        Some(found) => Ok(found),
        None => {
            let message = "depends on no adapter, such as queria-mysql or queria-sqlite";
            Err(format!("{} {message}", manifest.display()).into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths() {
        let path = |from: &str, to: &str| relative(Path::new(from), Path::new(to));
        assert_eq!(path("src", "migrations/V1__a.sql"), "../migrations/V1__a.sql");
        assert_eq!(path("src/db", "./src/db/sql/V1__a.sql"), "sql/V1__a.sql");
        assert_eq!(path("a/src", "a/../b/V1__a.sql"), "../../b/V1__a.sql");
    }
}
