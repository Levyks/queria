//! The databases that can tell what a list of migrations makes.

#[cfg(any(
    feature = "trixdb",
    feature = "mysql",
    feature = "postgres",
    feature = "oracle",
    feature = "sqlite"
))]
use queria::Migration;
use queria::schema::Schema;

use crate::Error;
use crate::config::{Engine, SqlFile};
#[cfg(any(feature = "mysql", feature = "postgres", feature = "oracle"))]
use remote::Server as _;

#[cfg(any(
    feature = "trixdb",
    feature = "mysql",
    feature = "postgres",
    feature = "oracle",
    feature = "sqlite"
))]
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
    Err("this program was built without TrixDB, so it needs --docker, --server or --database"
        .into())
}

/// Runs the migrations on an SQLite database in memory.
#[cfg(feature = "sqlite")]
pub fn sqlite(files: &[SqlFile]) -> Result<Schema, Error> {
    let db = queria_sqlite::Db::in_memory()?;
    let files = list(files);
    let migrations: Vec<_> = files.iter().map(|(name, sql)| Migration { name, sql }).collect();
    db.migrate(&migrations)?;
    Ok(db.schema()?)
}

#[cfg(not(feature = "sqlite"))]
pub fn sqlite(files: &[SqlFile]) -> Result<Schema, Error> {
    unsupported(Engine::Sqlite, files)
}

/// Runs the migrations on a new container, which is gone afterwards.
pub fn docker(engine: Engine, files: &[SqlFile], image: &str) -> Result<Schema, Error> {
    match engine {
        #[cfg(feature = "mysql")]
        Engine::MySql => queria_mysql::Db::docker(files, image),
        #[cfg(feature = "postgres")]
        Engine::Postgres => queria_postgres::Db::docker(files, image),
        #[cfg(feature = "oracle")]
        Engine::Oracle => queria_oracle::Db::docker(files, image),
        _ => unsupported(engine, (files, image)),
    }
}

/// Runs the migrations on a new database of a server, which is dropped afterwards.
pub fn server(engine: Engine, files: &[SqlFile], url: &str) -> Result<Schema, Error> {
    match engine {
        #[cfg(feature = "mysql")]
        Engine::MySql => queria_mysql::Db::server(files, url),
        #[cfg(feature = "postgres")]
        Engine::Postgres => queria_postgres::Db::server(files, url),
        #[cfg(feature = "oracle")]
        Engine::Oracle => queria_oracle::Db::server(files, url),
        _ => unsupported(engine, (files, url)),
    }
}

/// Reads the schema of a database, changing nothing.
pub fn read(engine: Engine, url: &str) -> Result<Schema, Error> {
    match engine {
        #[cfg(feature = "mysql")]
        Engine::MySql => remote::read::<queria_mysql::Db>(url),
        #[cfg(feature = "postgres")]
        Engine::Postgres => remote::read::<queria_postgres::Db>(url),
        #[cfg(feature = "oracle")]
        Engine::Oracle => remote::read::<queria_oracle::Db>(url),
        #[cfg(feature = "sqlite")]
        Engine::Sqlite => {
            let path = url.strip_prefix("sqlite:").unwrap_or(url);
            let path = path.strip_prefix("//").unwrap_or(path);
            Ok(queria_sqlite::__private::schema_of(path.as_ref())
                .map_err(|e| format!("can't read {path}: {e}"))?)
        }
        _ => unsupported(engine, url),
    }
}

/// Takes what this build has no use for.
fn unsupported<T>(engine: Engine, _: T) -> Result<Schema, Error> {
    let feature = match engine {
        Engine::TrixDb => {
            return Err("TrixDB runs inside this program; leave the option out".into());
        }
        Engine::MySql => "mysql",
        Engine::Postgres => "postgres",
        Engine::Oracle => "oracle",
        #[cfg(feature = "sqlite")]
        Engine::Sqlite => {
            return Err("SQLite runs inside this program; leave the option out".into());
        }
        #[cfg(not(feature = "sqlite"))]
        Engine::Sqlite => "sqlite",
    };
    Err(format!("this needs another build: cargo install queria-cli --features {feature}").into())
}

#[cfg(any(feature = "mysql", feature = "postgres", feature = "oracle"))]
mod remote {
    use std::time::{Duration, Instant};

    use super::*;

    /// What the program needs of an asynchronous adapter.
    pub trait Server: Sized {
        const NAME: &'static str;
        /// Where the server in a container listens.
        const PORT: &'static str;
        const USER: &'static str;
        /// For a container without a password, with the database `queria`.
        const ENVIRONMENT: [&'static str; 2];
        /// What follows the name in `DROP DATABASE`.
        const DROP: &'static str;

        /// Runs the migrations on a new container, which is gone afterwards.
        fn docker(files: &[SqlFile], image: &str) -> Result<Schema, Error> {
            docker::<Self>(files, image)
        }
        /// Runs the migrations on a new database of a server, which is dropped afterwards.
        fn server(files: &[SqlFile], url: &str) -> Result<Schema, Error> {
            server::<Self>(files, url)
        }
        fn connect(url: &str) -> queria::Result<Self>;
        async fn execute(&self, text: String) -> queria::Result<()>;
        async fn migrate(&self, migrations: &[Migration<'_>]) -> queria::Result<usize>;
        async fn schema(&self) -> queria::Result<Schema>;
        async fn close(self) -> queria::Result<()>;
    }

    macro_rules! server {
        ($adapter:ident { $($constants:tt)* }) => {
            impl Server for $adapter::Db {
                $($constants)*
                fn connect(url: &str) -> queria::Result<Self> {
                    Self::connect(url)
                }
                async fn execute(&self, text: String) -> queria::Result<()> {
                    $adapter::sql(text).execute(self).await.map(drop)
                }
                async fn migrate(&self, migrations: &[Migration<'_>]) -> queria::Result<usize> {
                    self.migrate(migrations).await
                }
                async fn schema(&self) -> queria::Result<Schema> {
                    self.schema().await
                }
                async fn close(self) -> queria::Result<()> {
                    self.close().await
                }
            }
        };
    }

    #[cfg(feature = "mysql")]
    server!(queria_mysql {
        const NAME: &'static str = "mysql";
        const PORT: &'static str = "3306";
        const USER: &'static str = "root";
        const ENVIRONMENT: [&'static str; 2] =
            ["MYSQL_ALLOW_EMPTY_PASSWORD=yes", "MYSQL_DATABASE=queria"];
        const DROP: &'static str = "";
    });
    #[cfg(feature = "postgres")]
    server!(queria_postgres {
        const NAME: &'static str = "postgres";
        const PORT: &'static str = "5432";
        const USER: &'static str = "postgres";
        const ENVIRONMENT: [&'static str; 2] =
            ["POSTGRES_HOST_AUTH_METHOD=trust", "POSTGRES_DB=queria"];
        // Connections take a moment to close.
        const DROP: &'static str = " WITH (FORCE)";
    });

    #[cfg(feature = "oracle")]
    server!(queria_oracle {
        const NAME: &'static str = "oracle";
        const PORT: &'static str = "1521";
        const USER: &'static str = "system:queria";
        // The second is for the images of Oracle itself.
        const ENVIRONMENT: [&'static str; 2] = ["ORACLE_PASSWORD=queria", "ORACLE_PWD=queria"];
        const DROP: &'static str = "";

        fn docker(files: &[SqlFile], image: &str) -> Result<Schema, Error> {
            let container = Container::start::<Self>(image)?;
            // Trying to log in while it sets the password would lock the account.
            let start = Instant::now();
            while !docker_command(&["logs", &container.0])?.contains("DATABASE IS READY TO USE") {
                if start.elapsed() > Duration::from_secs(600) {
                    return Err(format!("{image} didn't start within ten minutes").into());
                }
                container.check_running(Self::NAME)?;
                std::thread::sleep(Duration::from_millis(250));
            }
            let port = container.port(Self::PORT)?;
            // The free editions, since version 23 and before.
            let urls = ["FREEPDB1", "XEPDB1"]
                .map(|service| format!("oracle://{}@127.0.0.1:{port}/{service}", Self::USER));
            let url = run(async {
                for url in urls.iter().cycle() {
                    let db = Self::connect(url)?;
                    match db.execute("SELECT 1 FROM dual".to_owned()).await {
                        Ok(()) => return Ok(url),
                        Err(error) if start.elapsed() > Duration::from_secs(660) => {
                            return Err(format!("can't connect to {image}: {error}").into());
                        }
                        Err(_) => tokio::time::sleep(Duration::from_millis(250)).await,
                    }
                }
                unreachable!("it goes round")
            })?;
            Self::server(files, url)
            // Returning removes the container.
        }

        /// On a new user, which is what Oracle has instead of a new database.
        fn server(files: &[SqlFile], url: &str) -> Result<Schema, Error> {
            use queria_oracle::__private::Own;

            let own = run(async { Ok(Own::new(url).await?) })?;
            let schema = run(async { result(own.db.clone(), files).await });
            // Also after a mistake in a migration, and after Ctrl+C.
            let name = own.name.clone();
            let dropped = run(async { Ok(own.drop().await?) });
            let schema = schema?;
            dropped.map_err(|e| format!("can't drop the user {name}: {e}"))?;
            Ok(schema)
        }
    });

    /// What the migrations make of an empty database.
    async fn result<S: Server>(db: S, files: &[SqlFile]) -> Result<Schema, Error> {
        let files = list(files);
        let migrations: Vec<_> = files.iter().map(|(name, sql)| Migration { name, sql }).collect();
        db.migrate(&migrations).await?;
        let schema = db.schema().await?;
        db.close().await?;
        Ok(schema)
    }

    fn docker<S: Server>(files: &[SqlFile], image: &str) -> Result<Schema, Error> {
        let container = Container::start::<S>(image)?;
        let port = container.port(S::PORT)?;
        let url = format!("{}://{}@127.0.0.1:{port}/queria", S::NAME, S::USER);
        run(async {
            let db = S::connect(&url)?;
            let start = Instant::now();
            // The server refuses connections until it is ready.
            while let Err(error) = db.execute("SELECT 1".to_owned()).await {
                if start.elapsed() > Duration::from_secs(120) {
                    let message = format!("{image} didn't start within two minutes: {error}");
                    return Err(message.into());
                }
                container.check_running(S::NAME)?;
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            result(db, files).await
        })
        // Returning removes the container.
    }

    fn server<S: Server>(files: &[SqlFile], url: &str) -> Result<Schema, Error> {
        let name = format!("queria_generate_{}", std::process::id());
        let own = with_database(url, &name)?;
        run(async { Ok(S::connect(url)?.execute(format!("CREATE DATABASE {name}")).await?) })?;
        let schema = run(async { result(S::connect(&own)?, files).await });
        // Also after a mistake in a migration, and after Ctrl+C.
        let drop = format!("DROP DATABASE {name}{}", S::DROP);
        let dropped = run(async { Ok(S::connect(url)?.execute(drop).await?) });
        let schema = schema?;
        dropped.map_err(|e| format!("can't drop the database {name}: {e}"))?;
        Ok(schema)
    }

    pub fn read<S: Server>(url: &str) -> Result<Schema, Error> {
        run(async {
            let db = S::connect(url)?;
            let schema = db.schema().await?;
            db.close().await?;
            Ok(schema)
        })
    }

    /// The same server, with another database.
    fn with_database(url: &str, name: &str) -> Result<String, Error> {
        let (address, options) = match url.split_once('?') {
            Some((address, options)) => (address, format!("?{options}")),
            None => (url, String::new()),
        };
        let (scheme, server) =
            address.split_once("://").ok_or("--server needs a URL, such as postgres://me@host")?;
        let server = server.split('/').next().unwrap_or_default();
        Ok(format!("{scheme}://{server}/{name}{options}"))
    }

    fn run<T>(work: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        runtime.block_on(async {
            tokio::select! {
                result = work => result,
                _ = tokio::signal::ctrl_c() => Err("stopped".into()),
            }
        })
    }

    struct Container(String);

    impl Container {
        fn start<S: Server>(image: &str) -> Result<Self, Error> {
            // Only reachable from this computer, on any free port.
            let publish = format!("--publish=127.0.0.1::{}", S::PORT);
            let [a, b] = S::ENVIRONMENT.map(|variable| format!("--env={variable}"));
            let options = ["run", "--rm", "--detach", "--label=queria-cli", &a, &b, &publish];
            docker_command(&[&options[..], &[image]].concat()).map(Container)
        }

        fn port(&self, inside: &str) -> Result<String, Error> {
            let address = docker_command(&["port", &self.0, &format!("{inside}/tcp")])?;
            let port = address.lines().next().and_then(|line| line.rsplit(':').next());
            port.map(str::to_owned).ok_or_else(|| "docker gave the container no port".into())
        }

        fn check_running(&self, name: &str) -> Result<(), Error> {
            match docker_command(&["inspect", "--format={{.State.Running}}", &self.0]) {
                Ok(running) if running == "true" => Ok(()),
                _ => Err(format!("the container stopped; is it an image of {name}?").into()),
            }
        }
    }

    impl Drop for Container {
        fn drop(&mut self) {
            if let Err(error) = docker_command(&["rm", "--force", "--volumes", &self.0]) {
                eprintln!("can't remove the container {}: {error}", self.0);
            }
        }
    }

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

    #[test]
    fn databases() {
        let url = |url: &str| with_database(url, "x").unwrap();
        assert_eq!(url("mysql://a:b@c:1"), "mysql://a:b@c:1/x");
        assert_eq!(url("postgres://a@c/db?sslmode=require"), "postgres://a@c/x?sslmode=require");
        assert!(with_database("host=c", "x").is_err());
    }
}
