use std::str::FromStr;
use std::time::Duration;

use crate::error::{Error, Result};
#[cfg(feature = "tls")]
use crate::tls::TlsConfig;

/// How the server knows the database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceMethod {
    ServiceName(String),
    /// The older way.
    Sid(String),
}

/// Where a server is, and how to use it.
///
/// ```
/// use oracle_rs::Config;
///
/// let config = Config::new("localhost", 1521, "FREEPDB1", "user", "password");
/// let same: Config = "localhost:1521/FREEPDB1".parse()?;
/// let same = same.credentials("user", "password");
/// # assert_eq!(config.host, same.host);
/// # Ok::<_, oracle_rs::Error>(())
/// ```
#[derive(Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub service: ServiceMethod,
    pub username: String,
    pub(crate) password: String,
    pub(crate) connect_timeout: Duration,
    pub(crate) packet_size: u32,
    pub(crate) statement_cache_size: usize,
    pub(crate) inline_lobs: bool,
    pub(crate) session: Vec<(String, String)>,
    #[cfg(feature = "tls")]
    pub(crate) tls: Option<TlsConfig>,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("service", &self.service)
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

impl Config {
    pub fn new(
        host: impl Into<String>,
        port: u16,
        service_name: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Config {
            host: host.into(),
            port,
            service: ServiceMethod::ServiceName(service_name.into()),
            username: username.into(),
            password: password.into(),
            connect_timeout: Duration::from_secs(10),
            packet_size: 65_535,
            statement_cache_size: 20,
            inline_lobs: false,
            session: Vec::new(),
            #[cfg(feature = "tls")]
            tls: None,
        }
    }

    pub fn credentials(mut self, username: impl Into<String>, password: impl Into<String>) -> Self {
        self.username = username.into();
        self.password = password.into();
        self
    }

    /// How long connecting and logging in may take. 10 seconds unless set.
    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// The largest packet to ask for, the SDU. The server may choose a smaller one.
    pub fn sdu(mut self, bytes: u32) -> Self {
        self.packet_size = bytes.clamp(512, 2_097_152);
        self
    }

    /// How many statements the connection keeps open on the server, to run them again
    /// without parsing them. 20 unless set.
    pub fn statement_cache_size(mut self, size: usize) -> Self {
        self.statement_cache_size = size;
        self
    }

    /// Returns `CLOB` and `BLOB` columns as [`Value::String`](crate::Value) and
    /// [`Value::Bytes`](crate::Value), sent together with their rows. Otherwise they are
    /// locators, and each needs another trip to the server.
    pub fn inline_lobs(mut self, inline: bool) -> Self {
        self.inline_lobs = inline;
        self
    }

    /// Sets a parameter of the session while logging in, which saves an `ALTER SESSION`:
    /// `.session("TIME_ZONE", "+00:00")`.
    pub fn session(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.session.push((name.into(), value.into()));
        self
    }

    /// Encrypts the connection, which Oracle calls TCPS.
    #[cfg(feature = "tls")]
    pub fn tls(mut self, tls: TlsConfig) -> Self {
        self.tls = Some(tls);
        self
    }

    /// What the server's listener reads first.
    pub(crate) fn descriptor(&self) -> String {
        #[cfg(feature = "tls")]
        let protocol = if self.tls.is_some() { "TCPS" } else { "TCP" };
        #[cfg(not(feature = "tls"))]
        let protocol = "TCP";
        let (host, port) = (&self.host, self.port);
        let service = match &self.service {
            ServiceMethod::ServiceName(name) => format!("SERVICE_NAME={name}"),
            ServiceMethod::Sid(sid) => format!("SID={sid}"),
        };
        format!(
            "(DESCRIPTION=(ADDRESS=(PROTOCOL={protocol})(HOST={host})(PORT={port}))\
             (CONNECT_DATA=({service})))"
        )
    }
}

/// `host:port/service_name`, `host/service_name` or `host:port:sid`.
impl FromStr for Config {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        let bad = |why: &str| Error::Config(format!("`{text}` {why}"));
        let rest = text.trim().trim_start_matches('/');
        let (address, service) = match rest.split_once('/') {
            Some((address, name)) => (address, ServiceMethod::ServiceName(name.to_owned())),
            None => match rest.rsplit_once(':') {
                Some((address, sid)) if address.contains(':') => {
                    (address, ServiceMethod::Sid(sid.to_owned()))
                }
                _ => return Err(bad("isn't like host:port/service")),
            },
        };
        let (ServiceMethod::ServiceName(name) | ServiceMethod::Sid(name)) = &service;
        // An IPv6 address is in brackets.
        let (host, port) = match address.rsplit_once(':') {
            Some((host, port)) if !port.contains(']') => {
                (host, port.parse().map_err(|_| bad("has a port that isn't a number"))?)
            }
            _ => (address, 1521),
        };
        let host = host.trim_start_matches('[').trim_end_matches(']');
        if host.is_empty() || name.is_empty() {
            return Err(bad("needs a host and a service"));
        }
        Ok(Config { service, ..Config::new(host, port, "", "", "") })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings() {
        let parse = |text: &str| {
            let config: Config = text.parse().unwrap();
            (config.host, config.port, config.service)
        };
        let name = |name: &str| ServiceMethod::ServiceName(name.to_owned());
        assert_eq!(parse("db:1522/orders"), ("db".to_owned(), 1522, name("orders")));
        assert_eq!(parse("//db/orders"), ("db".to_owned(), 1521, name("orders")));
        assert_eq!(parse("[::1]:1522/orders"), ("::1".to_owned(), 1522, name("orders")));
        assert_eq!(parse("db:1522:ORCL").2, ServiceMethod::Sid("ORCL".to_owned()));
        for bad in ["", "db", "db:1522", "db:x/orders", "/orders", "db/"] {
            assert!(bad.parse::<Config>().is_err(), "{bad}");
        }
    }

    #[test]
    fn passwords_stay_secret() {
        let config = Config::new("db", 1521, "orders", "me", "hunter2");
        assert!(!format!("{config:?}").contains("hunter2"));
    }
}
