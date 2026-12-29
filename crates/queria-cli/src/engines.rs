//! The databases that can tell what a list of migrations makes.

#[cfg(any(
    feature = "trixdb",
    feature = "mysql",
    feature = "postgres",
    feature = "oracle",
    feature = "sqlite",
    feature = "sqlserver"
))]
use queria::Migration;
use queria::schema::Schema;

use crate::Error;
use crate::config::{Engine, SqlFile};

#[cfg(any(
    feature = "trixdb",
    feature = "mysql",
    feature = "postgres",
    feature = "oracle",
    feature = "sqlite",
    feature = "sqlserver"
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
        Engine::MySql => remote::docker::<queria_mysql::Db>(files, image),
        #[cfg(feature = "postgres")]
        Engine::Postgres => remote::docker::<queria_postgres::Db>(files, image),
        #[cfg(feature = "sqlserver")]
        Engine::SqlServer => remote::docker::<queria_sqlserver::Db>(files, image),
        #[cfg(feature = "oracle")]
        Engine::Oracle => remote::docker::<queria_oracle::Db>(files, image),
        _ => unsupported(engine, (files, image)),
    }
}

/// Runs the migrations on a new database of a server, which is dropped afterwards.
pub fn server(engine: Engine, files: &[SqlFile], url: &str) -> Result<Schema, Error> {
    match engine {
        #[cfg(feature = "mysql")]
        Engine::MySql => remote::server::<queria_mysql::Db>(files, url),
        #[cfg(feature = "postgres")]
        Engine::Postgres => remote::server::<queria_postgres::Db>(files, url),
        #[cfg(feature = "sqlserver")]
        Engine::SqlServer => remote::server::<queria_sqlserver::Db>(files, url),
        #[cfg(feature = "oracle")]
        Engine::Oracle => remote::server::<queria_oracle::Db>(files, url),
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
        #[cfg(feature = "sqlserver")]
        Engine::SqlServer => remote::read::<queria_sqlserver::Db>(url),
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
        Engine::SqlServer => "sqlserver",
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

#[cfg(any(feature = "mysql", feature = "postgres", feature = "oracle", feature = "sqlserver"))]
mod remote {
    use std::time::{Duration, Instant};

    use super::*;

    /// What the program needs of an asynchronous adapter.
    pub trait Server: Sized {
        const NAME: &'static str;
        /// Where the server in a container listens.
        const PORT: &'static str;

        /// A query that works on any version.
        const QUERY: &'static str = "SELECT 1";
        /// What a container writes when it can be connected to. Without this, trying tells.
        const READY: Option<&'static str> = None;

        /// How to start a container and get in.
        fn access() -> Result<Access, Error>;

        /// Makes an empty database on a server and connects to it.
        async fn create(url: &str, name: &str) -> Result<Self, Error>;
        async fn drop(url: &str, name: &str) -> queria::Result<()>;

        fn connect(url: &str) -> queria::Result<Self>;
        async fn execute(&self, text: String) -> queria::Result<()>;
        async fn migrate(&self, migrations: &[Migration<'_>]) -> queria::Result<usize>;
        async fn schema(&self) -> queria::Result<Schema>;
        async fn close(self) -> queria::Result<()>;
    }

    pub struct Access {
        /// Variables for the container.
        environment: Vec<String>,
        user: String,
        /// What follows the address in the URL, which can depend on the image.
        paths: &'static [&'static str],
    }

    macro_rules! server {
        ($adapter:ident { $($own:tt)* }) => {
            impl Server for $adapter::Db {
                $($own)*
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

    #[cfg(any(feature = "mysql", feature = "postgres"))]
    async fn execute<S: Server>(url: &str, text: String) -> queria::Result<()> {
        S::connect(url)?.execute(text).await
    }

    #[cfg(feature = "mysql")]
    server!(queria_mysql {
        const NAME: &'static str = "mysql";
        const PORT: &'static str = "3306";
        fn access() -> Result<Access, Error> {
            let environment = vec!["MYSQL_ALLOW_EMPTY_PASSWORD=yes".to_owned()];
            Ok(Access { environment, user: "root".to_owned(), paths: &[""] })
        }
        async fn create(url: &str, name: &str) -> Result<Self, Error> {
            let own = with_database(url, name)?;
            execute::<Self>(url, format!("CREATE DATABASE {name}")).await?;
            Ok(Self::connect(&own)?)
        }
        async fn drop(url: &str, name: &str) -> queria::Result<()> {
            execute::<Self>(url, format!("DROP DATABASE {name}")).await
        }
    });
    #[cfg(feature = "postgres")]
    server!(queria_postgres {
        const NAME: &'static str = "postgres";
        const PORT: &'static str = "5432";
        fn access() -> Result<Access, Error> {
            let environment = vec!["POSTGRES_HOST_AUTH_METHOD=trust".to_owned()];
            Ok(Access { environment, user: "postgres".to_owned(), paths: &["/postgres"] })
        }
        async fn create(url: &str, name: &str) -> Result<Self, Error> {
            let own = with_database(url, name)?;
            execute::<Self>(url, format!("CREATE DATABASE {name}")).await?;
            Ok(Self::connect(&own)?)
        }
        async fn drop(url: &str, name: &str) -> queria::Result<()> {
            // Connections take a moment to close.
            execute::<Self>(url, format!("DROP DATABASE {name} WITH (FORCE)")).await
        }
    });
    #[cfg(feature = "sqlserver")]
    server!(queria_sqlserver {
        const NAME: &'static str = "sqlserver";
        const PORT: &'static str = "1433";
        fn access() -> Result<Access, Error> {
            use std::hash::{BuildHasher, Hasher, RandomState};

            // Nobody but the person who runs this can accept it.
            if std::env::var("ACCEPT_EULA").as_deref() != Ok("Y") {
                let message = "the image of SQL Server only starts for who accepts Microsoft's \
                               license (https://go.microsoft.com/fwlink/?linkid=857698). To do so, \
                               set the environment variable ACCEPT_EULA=Y";
                return Err(message.into());
            }
            // It insists on a password with several kinds of characters.
            let password = format!("Aa1-{:016x}", RandomState::new().build_hasher().finish());
            let environment = vec![
                "ACCEPT_EULA=Y".to_owned(),
                "MSSQL_PID=Developer".to_owned(),
                format!("MSSQL_SA_PASSWORD={password}"),
            ];
            let paths = &["?trust_server_certificate=true"];
            Ok(Access { environment, user: format!("sa:{password}"), paths })
        }
        async fn create(url: &str, name: &str) -> Result<Self, Error> {
            let own = with_database(url, name)?;
            queria_sqlserver::__private::create_database(url, name).await?;
            Ok(Self::connect(&own)?)
        }
        async fn drop(url: &str, name: &str) -> queria::Result<()> {
            queria_sqlserver::__private::drop_database(url, name).await
        }
    });

    #[cfg(feature = "oracle")]
    server!(queria_oracle {
        const NAME: &'static str = "oracle";
        const PORT: &'static str = "1521";
        const QUERY: &'static str = "SELECT 1 FROM dual";
        // Trying to log in while it sets the password would lock the account.
        const READY: Option<&'static str> = Some("DATABASE IS READY TO USE");
        fn access() -> Result<Access, Error> {
            // The second is for the images of Oracle itself.
            let environment =
                vec!["ORACLE_PASSWORD=queria".to_owned(), "ORACLE_PWD=queria".to_owned()];
            // The free editions: since version 23, before that, and of 11g, which has no databases
            // inside another.
            let paths = &["/FREEPDB1", "/XEPDB1", "/XE"];
            Ok(Access { environment, user: "system:queria".to_owned(), paths })
        }
        /// A user, which in Oracle has tables of its own.
        async fn create(url: &str, name: &str) -> Result<Self, Error> {
            Ok(queria_oracle::__private::create_user(url, name).await?.0)
        }
        async fn drop(url: &str, name: &str) -> queria::Result<()> {
            queria_oracle::__private::drop_user(url, name).await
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

    /// Runs the migrations on a new container, which is gone afterwards.
    pub fn docker<S: Server>(files: &[SqlFile], image: &str) -> Result<Schema, Error> {
        let Access { environment, user, paths } = S::access()?;
        let container = Container::start::<S>(image, &environment)?;
        let start = Instant::now();
        let wait = || {
            if start.elapsed() > Duration::from_secs(600) {
                return Err(format!("{image} didn't start within ten minutes").into());
            }
            std::thread::sleep(Duration::from_millis(250));
            container.check_running(S::NAME)
        };
        while S::READY.is_some_and(|text| !container.wrote(text)) {
            wait()?;
        }
        let port = container.port(S::PORT)?;
        let url = |path: &&str| format!("{}://{user}@127.0.0.1:{port}{path}", S::NAME);
        for url in paths.iter().map(url).cycle() {
            // The server refuses connections until it is ready.
            match run(async { Ok(S::connect(&url)?.execute(S::QUERY.to_owned()).await) })? {
                Ok(()) => return server::<S>(files, &url),
                Err(error) => wait().map_err(|e: Error| format!("{e}: {error}"))?,
            }
        }
        unreachable!("it goes round")
        // Returning removes the container.
    }

    /// Runs the migrations on a new database of a server, which is dropped afterwards.
    pub fn server<S: Server>(files: &[SqlFile], url: &str) -> Result<Schema, Error> {
        let name = format!("queria_generate_{}", std::process::id());
        let own = run(S::create(url, &name))?;
        let schema = run(result(own, files));
        // Also after a mistake in a migration, and after Ctrl+C.
        let dropped = run(async { Ok(S::drop(url, &name).await?) });
        let schema = schema?;
        dropped.map_err(|e| format!("can't drop {name}: {e}"))?;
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
    #[cfg(any(feature = "mysql", feature = "postgres", feature = "sqlserver"))]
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
        fn start<S: Server>(image: &str, environment: &[String]) -> Result<Self, Error> {
            // Only reachable from this computer, on any free port.
            let publish = format!("--publish=127.0.0.1::{}", S::PORT);
            let variables: Vec<_> = environment.iter().map(|v| format!("--env={v}")).collect();
            let mut arguments = vec!["run", "--rm", "--detach", "--label=queria-cli", &publish];
            arguments.extend(variables.iter().map(String::as_str));
            arguments.push(image);
            docker_command(&arguments).map(Container)
        }

        fn port(&self, inside: &str) -> Result<String, Error> {
            let address = docker_command(&["port", &self.0, &format!("{inside}/tcp")])?;
            let port = address.lines().next().and_then(|line| line.rsplit(':').next());
            port.map(str::to_owned).ok_or_else(|| "docker gave the container no port".into())
        }

        /// Whether it wrote a text, on either of its outputs.
        fn wrote(&self, text: &str) -> bool {
            let logs = std::process::Command::new("docker").args(["logs", &self.0]).output();
            logs.is_ok_and(|logs| {
                [logs.stdout, logs.stderr].iter().any(|o| String::from_utf8_lossy(o).contains(text))
            })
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

    #[cfg(any(feature = "mysql", feature = "postgres", feature = "sqlserver"))]
    #[test]
    fn databases() {
        let url = |url: &str| with_database(url, "x").unwrap();
        assert_eq!(url("mysql://a:b@c:1"), "mysql://a:b@c:1/x");
        assert_eq!(url("postgres://a@c/db?sslmode=require"), "postgres://a@c/x?sslmode=require");
        assert_eq!(url("sqlserver://a:b@c:1?encrypt=false"), "sqlserver://a:b@c:1/x?encrypt=false");
        assert!(with_database("host=c", "x").is_err());
    }
}
