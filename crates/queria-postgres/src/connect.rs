//! Making connections, and keeping them for the next user.

use std::num::NonZeroUsize;
use std::time::Duration;

use deadpool::managed::{self, Metrics, Object, RecycleError, RecycleResult};
use lru::LruCache;
use percent_encoding::percent_decode_str;
use queria::{Error, Result};
use tokio_postgres::config::Host;
use tokio_postgres::{Client, Config, Connection, Statement};

use crate::convert::error;

/// Prepared statements that each connection keeps.
const STATEMENTS: NonZeroUsize = NonZeroUsize::new(256).expect("it isn't zero");
/// `timestamptz` arrives in UTC anyway. This makes functions such as `start_of_day` agree.
const SETUP: &str = "SET TIME ZONE 'UTC'";

pub type Pool = managed::Pool<Manager>;

/// A connection that stays open between its users.
pub struct Server {
    pub client: Client,
    pub statements: Statements,
}

/// The latest prepared statements of a connection, by their SQL.
pub struct Statements(LruCache<Box<str>, Prepared>);

#[derive(Clone)]
pub struct Prepared {
    pub statement: Statement,
    /// It calls a function that changes something for the rest of the connection.
    pub alters: bool,
}

/// Undoes what someone may have done to a connection. It is `DISCARD ALL` without the
/// prepared statements, as the driver needs some of its own and can't make them again.
const RESET: &str =
    "CLOSE ALL; SET SESSION AUTHORIZATION DEFAULT; RESET ROLE; RESET ALL; UNLISTEN *;
    SELECT pg_advisory_unlock_all(); DISCARD TEMP; DISCARD SEQUENCES";
/// The same for what only `SET` changes.
pub const RESET_SETTINGS: &str = "SET SESSION AUTHORIZATION DEFAULT; RESET ROLE; RESET ALL";

#[cfg(feature = "tls")]
type Tls = tokio_postgres_rustls::MakeRustlsConnect;
#[cfg(not(feature = "tls"))]
type Tls = tokio_postgres::NoTls;

#[derive(Clone)]
pub struct Manager {
    config: Config,
    tls: Tls,
    /// The time zone was chosen with `options=-c timezone=...`.
    own_time_zone: bool,
}

/// What the URL says beyond what the driver knows.
#[derive(Debug, Default, PartialEq)]
struct Extra {
    pool_max: Option<usize>,
    root_certificate: Option<String>,
}

/// Takes our own options out of a URL, and puts others in the driver's words.
fn split_url(url: &str) -> Result<(String, Extra)> {
    let mut extra = Extra::default();
    let Some((start, query)) = url.split_once('?').filter(|_| url.contains("://")) else {
        return Ok((url.to_owned(), extra));
    };
    let mut kept = Vec::new();
    for option in query.split('&') {
        match option.split_once('=') {
            Some(("pool_max", value)) => {
                let most = value.parse().ok().filter(|most| *most > 0);
                extra.pool_max = Some(most.ok_or_else(|| {
                    Error::Unsupported(format!("`pool_max={value}` needs a number above zero"))
                })?);
            }
            Some(("sslrootcert", value)) => {
                let path = percent_decode_str(value).decode_utf8();
                let path = path.map_err(|_| {
                    Error::Unsupported(format!("`sslrootcert={value}` isn't UTF-8 text"))
                })?;
                extra.root_certificate = Some(path.into_owned());
            }
            // Certificates are always checked in full.
            Some(("sslmode", "verify-ca" | "verify-full")) => {
                kept.push("sslmode=require".to_owned());
            }
            _ => kept.push(option.to_owned()),
        }
    }
    let mark = if kept.is_empty() { "" } else { "?" };
    Ok((format!("{start}{mark}{}", kept.join("&")), extra))
}

/// A pool for a URL. It connects when first used.
pub fn pool(url: &str) -> Result<Pool> {
    let (url, extra) = split_url(url)?;
    let config: Config = url.parse().map_err(error)?;
    let manager = Manager::new(config, extra.root_certificate.as_deref())?;
    Ok(build(manager, extra.pool_max.unwrap_or(20)))
}

/// A pool for another database of the same server.
pub fn sibling(url: &str, database: &str) -> Result<Pool> {
    let mut manager = pool(url)?.manager().clone();
    manager.config.dbname(database);
    Ok(build(manager, 20))
}

pub fn pool_with(config: Config, most: usize) -> Result<Pool> {
    Ok(build(Manager::new(config, None)?, most.max(1)))
}

fn build(manager: Manager, most: usize) -> Pool {
    let pool = Pool::builder(manager)
        .max_size(most)
        // The latest one has the statements that are in use, and the others can rest.
        .queue_mode(managed::QueueMode::Lifo);
    pool.build().expect("only timeouts need a runtime")
}

impl Manager {
    fn new(config: Config, root_certificate: Option<&str>) -> Result<Self> {
        let options = config.get_options().unwrap_or_default().to_lowercase();
        let own_time_zone = options.contains("timezone");
        Ok(Manager { config, tls: tls(root_certificate)?, own_time_zone })
    }

    #[allow(clippy::clone_on_copy, reason = "it is only `Copy` without the feature `tls`")]
    fn tls(&self) -> Tls {
        self.tls.clone()
    }

    /// A name can have several addresses, as `localhost` does. The driver would try them all
    /// and report what the last one said. This stops at the first where a server answers, so
    /// that a wrong password isn't reported as a refused connection.
    async fn connect(&self) -> Result<Client, tokio_postgres::Error> {
        let mut attempts = vec![self.config.clone()];
        let ports = self.config.get_ports();
        if let ([Host::Tcp(name)], []) = (self.config.get_hosts(), self.config.get_hostaddrs())
            && let port = ports.first().copied().unwrap_or(5432)
            && let Ok(addresses) = tokio::net::lookup_host((name.as_str(), port)).await
        {
            let mut addresses: Vec<_> = addresses.map(|a| a.ip()).collect();
            addresses.dedup();
            if addresses.len() > 1 {
                attempts = vec![self.config.clone(); addresses.len()];
                for (config, address) in attempts.iter_mut().zip(addresses) {
                    config.hostaddr(address);
                }
            }
        }
        let last = attempts.len() - 1;
        for config in &attempts[..last] {
            match config.connect(self.tls()).await {
                Err(e) if is_unreachable(&e) => {}
                result => return result.map(spawn),
            }
        }
        attempts[last].connect(self.tls()).await.map(spawn)
    }

    pub async fn setup(&self, client: &Client) -> Result<(), tokio_postgres::Error> {
        if self.own_time_zone { Ok(()) } else { client.batch_execute(SETUP).await }
    }

    /// Asks the server to stop what a connection is doing. The connection isn't used again,
    /// because the request may arrive late and would stop the next statement.
    pub async fn cancel(&self, server: Server) {
        // If it fails, the server finishes the statement for nobody.
        let _ = server.client.cancel_token().cancel_query(self.tls()).await;
    }
}

/// Runs what does the reading and writing. When it fails, so do the calls on the client.
fn spawn<S, T>((client, connection): (Client, Connection<S, T>)) -> Client
where
    Connection<S, T>: Future<Output = Result<(), tokio_postgres::Error>> + Send + 'static,
{
    tokio::spawn(connection);
    client
}

/// Whether nothing answered at an address.
fn is_unreachable(error: &tokio_postgres::Error) -> bool {
    use std::io::ErrorKind::*;

    let source = std::error::Error::source(error);
    source.and_then(|e| e.downcast_ref::<std::io::Error>()).is_some_and(|e| {
        matches!(
            e.kind(),
            ConnectionRefused | TimedOut | HostUnreachable | NetworkUnreachable | AddrNotAvailable
        )
    })
}

#[cfg(feature = "tls")]
fn tls(root_certificate: Option<&str>) -> Result<Tls> {
    use std::sync::Arc;

    use rustls::pki_types::{CertificateDer, pem::PemObject};

    let mut roots = rustls::RootCertStore::empty();
    match root_certificate {
        Some(path) => {
            let failed = |e: &dyn std::fmt::Display| {
                Error::Unsupported(format!("can't use the certificate in {path}: {e}"))
            };
            for certificate in CertificateDer::pem_file_iter(path).map_err(|e| failed(&e))? {
                roots.add(certificate.map_err(|e| failed(&e))?).map_err(|e| failed(&e))?;
            }
        }
        None => roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
    }
    #[allow(deprecated, reason = "the other provider, aws-lc, needs a C compiler and CMake")]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(Error::other)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Tls::new(config))
}

#[cfg(not(feature = "tls"))]
fn tls(root_certificate: Option<&str>) -> Result<Tls> {
    match root_certificate {
        Some(_) => Err(Error::Unsupported("`sslrootcert` needs the feature `tls`".to_owned())),
        None => Ok(tokio_postgres::NoTls),
    }
}

impl managed::Manager for Manager {
    type Type = Server;
    type Error = tokio_postgres::Error;

    async fn create(&self) -> Result<Server, tokio_postgres::Error> {
        let client = self.connect().await?;
        self.setup(&client).await?;
        Ok(Server { client, statements: Statements(LruCache::new(STATEMENTS)) })
    }

    async fn recycle(&self, server: &mut Server, _: &Metrics) -> RecycleResult<Self::Error> {
        if server.client.is_closed() {
            return Err(RecycleError::message("the server closed the connection"));
        }
        Ok(())
    }
}

impl Statements {
    /// A statement that is ready, if it was prepared before.
    pub fn get(&mut self, sql: &str) -> Option<Prepared> {
        self.0.get(sql).cloned()
    }

    pub async fn prepare(
        &mut self,
        client: &Client,
        sql: &str,
    ) -> Result<Prepared, tokio_postgres::Error> {
        let prepared =
            Prepared { statement: client.prepare(sql).await?, alters: alters_connection(sql) };
        self.0.put(sql.into(), prepared.clone());
        Ok(prepared)
    }

    pub fn forget_all(&mut self) {
        self.0.clear();
    }
}

/// Whether a `SELECT` calls a function that does what `SET` or `LISTEN` do. The ones with
/// `_xact_` end with the transaction. One reset too many does no harm.
fn alters_connection(sql: &str) -> bool {
    let sql = sql.to_ascii_lowercase();
    ["set_config", "pg_advisory_lock", "pg_try_advisory_lock", "into temp"]
        .iter()
        .any(|text| sql.contains(text))
}

/// Whether a command makes or removes prepared statements by name.
pub fn changes_statements(sql: &str) -> bool {
    let sql = sql.to_ascii_lowercase();
    ["prepare", "deallocate", "discard"].iter().any(|text| sql.contains(text))
}

/// Whether nothing is lost if the server stops halfway, as far as the text tells. A word that
/// is there for another reason only costs time.
pub fn only_reads(statement: &queria::Statement) -> bool {
    let sql = statement.sql.to_ascii_lowercase();
    statement.starts_with("SELECT")
        || !["insert", "update", "delete", "merge", "call"].iter().any(|word| sql.contains(word))
}

impl Server {
    /// Makes the connection like a new one: without a transaction, and if something may have
    /// `altered` it, without settings, locks and temporary tables.
    pub async fn clean(
        &mut self,
        manager: &Manager,
        altered: bool,
    ) -> Result<(), tokio_postgres::Error> {
        self.client.batch_execute("ROLLBACK").await?;
        if altered {
            self.client.batch_execute(RESET).await?;
            manager.setup(&self.client).await?;
        }
        Ok(())
    }
}

/// A connection that doesn't go back to the pool if the cleaning ends in any unusual way,
/// such as a panic because the runtime has no timers, or the end of the runtime.
struct Unclean(Option<Object<Manager>>);

impl Unclean {
    fn get(&mut self) -> &mut Object<Manager> {
        self.0.as_mut().expect("it is there until it is clean")
    }
}

impl Drop for Unclean {
    fn drop(&mut self) {
        if let Some(server) = self.0.take() {
            drop(Object::take(server));
        }
    }
}

/// Gives a connection back after cleaning it, without anyone waiting for that. With
/// `unread`, there are rows that nobody wanted, and they arrive first.
pub fn clean_later(server: Object<Manager>, altered: bool, unread: bool) {
    /// How long rows may still arrive. After that, a new connection is quicker.
    const REST: Duration = Duration::from_millis(250);
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        // Nobody can clean it. Closing it undoes everything too.
        drop(Object::take(server));
        return;
    };
    let pool = Object::pool(&server);
    // From here on, as the runtime may end before it gets to this.
    let mut server = Unclean(Some(server));
    runtime.spawn(async move {
        let Some(pool) = pool else { return };
        let clean = server.get().clean(pool.manager(), altered);
        let cleaned = match unread {
            true => tokio::time::timeout(REST, clean).await,
            false => Ok(clean.await),
        };
        match cleaned {
            Ok(Ok(())) => drop(server.0.take()),
            Ok(Err(_)) => drop(server),
            Err(_) => {
                if let Some(server) = server.0.take() {
                    pool.manager().cancel(Object::take(server)).await;
                }
            }
        }
    });
}

/// Stops what a connection is doing and closes it.
pub fn stop(server: Object<Manager>) {
    let pool = Object::pool(&server);
    let server = Object::take(server);
    if let (Ok(runtime), Some(pool)) = (tokio::runtime::Handle::try_current(), pool) {
        runtime.spawn(async move { pool.manager().cancel(server).await });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let split = |url: &str| split_url(url).unwrap();
        let plain = "postgres://me:pw@host/db";
        assert_eq!(split(plain), (plain.to_owned(), Extra::default()));
        let (url, extra) =
            split(&format!("{plain}?pool_max=5&sslmode=verify-full&sslrootcert=/a%20b.pem"));
        assert_eq!(url, format!("{plain}?sslmode=require"));
        assert_eq!(
            extra,
            Extra { pool_max: Some(5), root_certificate: Some("/a b.pem".to_owned()) }
        );
        assert_eq!(split(&format!("{plain}?pool_max=1")).0, plain);
        assert!(split_url(&format!("{plain}?pool_max=0")).is_err());
        assert_eq!(split("host=/run user=me").0, "host=/run user=me");
        assert!(pool("postgres://me@host/db?colour=red").is_err());
        assert_eq!(pool("postgres://me@host/db?pool_max=3").unwrap().status().max_size, 3);
    }
}
