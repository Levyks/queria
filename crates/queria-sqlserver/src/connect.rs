//! Making connections, and keeping them for the next user.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use deadpool::managed::{self, Metrics, Object, RecycleError, RecycleResult};
use futures_util::TryStreamExt as _;
use percent_encoding::percent_decode_str;
use queria::{Error, Result};
use socket2::{SockRef, TcpKeepalive};
use tiberius::error::Error as DriverError;
use tiberius::{AuthMethod, Command, Config, EncryptionLevel, Row};
use tokio::net::TcpStream;

use crate::socket::{self, Socket};

/// The options that this crate counts on, as a server or a user can have others. The first ones
/// are also what indexes on views and on computed columns need. The language is that of the
/// messages, which are the only place where the server names a constraint.
pub const SETUP: &str = "SET ANSI_NULLS, ANSI_PADDING, ANSI_WARNINGS, ARITHABORT, \
     CONCAT_NULL_YIELDS_NULL, QUOTED_IDENTIFIER ON; \
     SET NOCOUNT, NUMERIC_ROUNDABORT, IMPLICIT_TRANSACTIONS OFF; \
     SET LANGUAGE us_english; \
     SET XACT_ABORT ON; SET TRANSACTION ISOLATION LEVEL READ COMMITTED";
/// Ends whatever transaction there is.
pub const ROLLBACK: &str = "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION; \
     SET XACT_ABORT ON; SET TRANSACTION ISOLATION LEVEL READ COMMITTED";

pub type Pool = managed::Pool<Manager>;
pub type Client = tiberius::Client<Socket>;

/// A connection that stays open between its users.
pub struct Server {
    pub client: Client,
    stream: Arc<TcpStream>,
    /// Statements whose tables have triggers, so that what they return takes another way.
    pub with_triggers: HashSet<String>,
}

#[derive(Clone)]
pub struct Manager {
    config: Config,
}

fn unsupported(message: String) -> Error {
    Error::Unsupported(message)
}

/// Reads a URL such as `sqlserver://user:password@host:1433/database?pool_max=50`. Returns the
/// most connections too.
fn parse(url: &str) -> Result<(Config, usize)> {
    let mut config = Config::new();
    let rest = url.strip_prefix("sqlserver://").or_else(|| url.strip_prefix("mssql://"));
    let rest = rest.ok_or_else(|| {
        unsupported("the URL must be like sqlserver://user:password@host:1433/database".to_owned())
    })?;
    let decode = |text: &str| {
        let text = percent_decode_str(text).decode_utf8();
        text.map(|t| t.into_owned()).map_err(|_| unsupported("the URL isn't UTF-8 text".to_owned()))
    };
    let (rest, options) = rest.split_once('?').unwrap_or((rest, ""));
    // A password can have an `@` that somebody forgot to write as `%40`.
    let (user, rest) = rest.rsplit_once('@').ok_or_else(|| {
        let message = "the URL has no user; for other ways to sign in, use `Db::with_config`";
        unsupported(message.to_owned())
    })?;
    let (address, database) = rest.split_once('/').unwrap_or((rest, ""));
    let (user, password) = user.split_once(':').unwrap_or((user, ""));
    config.authentication(AuthMethod::sql_server(decode(user)?, decode(password)?));
    // An IPv6 address stands in brackets, as it has colons itself.
    let (host, port) = match address.rsplit_once(':') {
        Some((host, port)) if !port.ends_with(']') => (host, port),
        _ => (address, "1433"),
    };
    config.host(host);
    let bad = || unsupported(format!("`{port}` isn't a port"));
    config.port(port.parse().map_err(|_| bad())?);
    if !database.is_empty() {
        config.database(decode(database)?);
    }
    // Nobody else gives up on a slow statement either.
    config.command_timeout(None);
    config.application_name("queria");

    let (mut most, mut encrypt, mut authority) = (20, "true", None);
    let mut trust = false;
    for option in options.split('&').filter(|option| !option.is_empty()) {
        let (name, value) = option.split_once('=').unwrap_or((option, ""));
        let flag = || match value {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(unsupported(format!("`{option}` needs true or false"))),
        };
        match name {
            "pool_max" => {
                let number = value.parse().ok().filter(|most| *most > 0);
                most = number.ok_or_else(|| {
                    unsupported(format!("`pool_max={value}` needs a number above zero"))
                })?;
            }
            "encrypt" => encrypt = value,
            "trust_server_certificate" => trust = flag()?,
            "ca_certificate" => authority = Some(decode(value)?),
            "app_name" => config.application_name(decode(value)?),
            _ => {
                return Err(unsupported(format!(
                    "`{name}` isn't an option; there are pool_max, encrypt, \
                     trust_server_certificate, ca_certificate and app_name"
                )));
            }
        }
    }
    match (encrypt, cfg!(feature = "tls")) {
        ("false", false) => config.encryption(EncryptionLevel::NotSupported),
        ("false", true) => {
            // Signing in is encrypted even so, with whatever certificate the server has.
            config.encryption(EncryptionLevel::Off);
            trust = true;
        }
        ("true", false) => {
            let message = "an encrypted connection needs the feature `tls`; for one without, add \
                           `encrypt=false` to the URL";
            return Err(unsupported(message.to_owned()));
        }
        ("true", true) => config.encryption(EncryptionLevel::Required),
        (other, _) => {
            let message = format!("`encrypt={other}` needs true or false");
            return Err(unsupported(message));
        }
    }
    match authority {
        Some(_) if trust => {
            let message = "`ca_certificate` has no use where any certificate is trusted";
            return Err(unsupported(message.to_owned()));
        }
        Some(path) => config.trust_cert_ca(path),
        None if trust => config.trust_cert(),
        None => {}
    }
    Ok((config, most))
}

/// A pool for a URL. It connects when first used.
pub fn pool(url: &str) -> Result<Pool> {
    let (config, most) = parse(url)?;
    Ok(pool_with(config, most))
}

/// A pool for another database of the same server.
pub fn sibling(url: &str, database: &str) -> Result<Pool> {
    let (mut config, most) = parse(url)?;
    config.database(database);
    Ok(pool_with(config, most))
}

pub fn pool_with(config: Config, most: usize) -> Pool {
    let pool = Pool::builder(Manager { config })
        .max_size(most.max(1))
        // The others can rest, and be closed by whoever is in between.
        .queue_mode(managed::QueueMode::Lifo);
    pool.build().expect("only timeouts need a runtime")
}

impl managed::Manager for Manager {
    type Type = Server;
    type Error = DriverError;

    async fn create(&self) -> Result<Server, DriverError> {
        let mut config = self.config.clone();
        // Azure can send a client to another address, and that one won't send it on forever.
        for _ in 0..4 {
            let stream =
                TcpStream::connect(config.get_addr()).await.map_err(|e| DriverError::Io {
                    kind: e.kind(),
                    message: format!("can't connect to {}: {e}", config.get_addr()),
                })?;
            stream.set_nodelay(true)?;
            // What is between here and the server forgets connections that are silent for some
            // minutes, as in Azure. The next call would wait very long for an answer.
            let alive = TcpKeepalive::new()
                .with_time(Duration::from_secs(30))
                .with_interval(Duration::from_secs(1));
            SockRef::from(&stream).set_tcp_keepalive(&alive)?;
            let stream = Arc::new(stream);
            // Signing in is a large future. In a debug build on Windows, copies of it on the way
            // here could fill the stack of the main thread.
            let connecting = Box::pin(Client::connect(config.clone(), Socket(stream.clone())));
            match connecting.await {
                Err(DriverError::Routing { host, port }) => {
                    config.host(host);
                    config.port(port);
                }
                Err(e) => return Err(e),
                Ok(client) => {
                    let mut server = Server { client, stream, with_triggers: HashSet::new() };
                    server.batch(SETUP).await?;
                    return Ok(server);
                }
            }
        }
        Err(DriverError::Protocol("the server keeps sending clients to other addresses".into()))
    }

    async fn recycle(&self, server: &mut Server, _: &Metrics) -> RecycleResult<DriverError> {
        if socket::is_open(&server.stream) {
            Ok(())
        } else {
            Err(RecycleError::message("the server closed the connection"))
        }
    }
}

impl Server {
    /// Runs SQL as it is, to its end. Returns the rows of every result.
    pub async fn batch(&mut self, sql: &str) -> Result<Vec<Row>, DriverError> {
        let mut found = Vec::new();
        let mut stream = self.client.simple_query(sql).await?;
        while let Some(item) = stream.try_next().await? {
            found.extend(item.into_row());
        }
        Ok(found)
    }

    /// Makes the connection like a new one: without a transaction, and if something may have
    /// `altered` it, also without settings, locks and temporary tables.
    async fn clean(&mut self, altered: bool) -> Result<(), DriverError> {
        if altered {
            let reset = Command::new("sp_reset_connection").exec(&mut self.client).await?;
            reset.into_command_result().await?;
        }
        self.batch(if altered { SETUP } else { ROLLBACK }).await.map(drop)
    }
}

/// A connection that doesn't go back to the pool if the cleaning ends in any unusual way,
/// such as a panic because the runtime has no timers, or the end of the runtime.
struct Unclean(Option<Object<Manager>>);

impl Drop for Unclean {
    fn drop(&mut self) {
        if let Some(server) = self.0.take() {
            close(server);
        }
    }
}

/// Gives a connection back after cleaning it, without anyone waiting for that. With
/// `unread`, there are rows that nobody wanted, and they arrive first.
pub fn clean_later(server: Object<Manager>, altered: bool, unread: bool) {
    /// How long rows may still arrive. After that, a new connection is quicker.
    const REST: Duration = Duration::from_millis(250);
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        // Nobody can clean it.
        close(server);
        return;
    };
    // From here on, as the runtime may end before it gets to this.
    let mut server = Unclean(Some(server));
    runtime.spawn(async move {
        let Some(dirty) = &mut server.0 else { return };
        let clean = dirty.clean(altered);
        let cleaned = match unread {
            true => tokio::time::timeout(REST, clean).await.is_ok_and(|cleaned| cleaned.is_ok()),
            false => clean.await.is_ok(),
        };
        if cleaned {
            drop(server.0.take());
        }
    });
}

/// Closes a connection. The server notices at once, stops what it is doing for it, and undoes
/// its transaction.
pub fn close(server: Object<Manager>) {
    drop(Object::take(server));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let address = |url: &str| parse(url).unwrap().0.get_addr();
        assert_eq!(address("sqlserver://sa:x@db.example/app"), "db.example:1433");
        assert_eq!(address("mssql://sa:p%40ss@10.0.0.1:55433"), "10.0.0.1:55433");
        assert_eq!(address("sqlserver://sa:x@[::1]:1500/app"), "[::1]:1500");
        assert_eq!(address("sqlserver://sa:x@[::1]"), "[::1]:1433");
        assert_eq!(parse("sqlserver://sa@h?pool_max=7").unwrap().1, 7);
        let error = |url: &str| parse(url).unwrap_err().to_string();
        assert!(error("postgres://sa@h").contains("must be like"));
        assert!(error("sqlserver://h/db").contains("no user"));
        assert!(error("sqlserver://sa@h?pool_max=0").contains("above zero"));
        assert!(error("sqlserver://sa@h?colour=red").contains("isn't an option"));
        assert!(error("sqlserver://sa@h?encrypt=maybe").contains("true or false"));
        assert!(error("sqlserver://sa@h:x").contains("isn't a port"));
        let both = "sqlserver://sa@h?ca_certificate=a.pem&trust_server_certificate=true";
        assert!(error(both).contains("no use"));
    }
}
