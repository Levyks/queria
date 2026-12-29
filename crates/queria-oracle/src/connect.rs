//! Making connections, and keeping them for the next user.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use deadpool::managed::{self, Metrics, Object, RecycleError, RecycleResult};
use oracle_thin::{Config, Connection, ObjectType, ServiceMethod, Value as Wire};
use percent_encoding::percent_decode_str;
use queria::{Error, Kind, Result, Statement, Value};

use crate::convert::{self, to_oracle};
use crate::dialect::{self, Form};
use crate::login::Logins;

/// Statements that each connection keeps ready. Servers allow 300 at once by default, and the
/// ones that a procedure opens count too.
const STATEMENTS: usize = 100;

/// What dates, numbers and comparisons depend on, whatever the server and the computer say. In
/// UTC, a value without a time zone is the same in a column that has one.
const SETTINGS: [(&str, &str); 7] = [
    ("TIME_ZONE", "+00:00"),
    ("NLS_NUMERIC_CHARACTERS", ".,"),
    ("NLS_DATE_FORMAT", "YYYY-MM-DD HH24:MI:SS"),
    ("NLS_TIMESTAMP_FORMAT", "YYYY-MM-DD HH24:MI:SS.FF"),
    ("NLS_TIMESTAMP_TZ_FORMAT", "YYYY-MM-DD HH24:MI:SS.FF TZH:TZM"),
    ("NLS_COMP", "BINARY"),
    ("NLS_SORT", "BINARY"),
];

pub type Pool = managed::Pool<Manager>;

/// A connection that stays open between its users.
pub struct Server {
    pub connection: Connection,
    /// What the session was like before the first block ran.
    before: Option<Vec<Setting>>,
    /// How to write SQL for its version.
    pub form: &'static Form,
    pub places: Arc<Places>,
    lists: Arc<Lists>,
}

/// Something that lasts as long as the connection.
#[derive(Debug, PartialEq)]
struct Setting {
    kind: String,
    name: String,
    value: String,
}

/// What kind of [`Setting`] each of these is decides how it is restored. The rest can't be:
/// contexts, which only their own packages may change and which often decide who sees which rows,
/// and roles.
const LANGUAGE: &str = "language";
const SESSION: &str = "session";
const APPLICATION: &str = "application";
/// Reads every [`Setting`].
const LOOK: &str = "
    SELECT CASE WHEN parameter IN ('NLS_LANGUAGE', 'NLS_TERRITORY') THEN 'language'
                ELSE 'session' END, parameter, value FROM nls_session_parameters
    UNION ALL SELECT 'session', 'TIME_ZONE', SESSIONTIMEZONE FROM dual
    UNION ALL SELECT 'session', 'CURRENT_SCHEMA', SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM dual
    UNION ALL SELECT 'session', 'EDITION', SYS_CONTEXT('USERENV', 'CURRENT_EDITION_NAME') FROM dual
    UNION ALL SELECT 'application', '1', SYS_CONTEXT('USERENV', 'CLIENT_IDENTIFIER') FROM dual
    UNION ALL SELECT 'application', '2', SYS_CONTEXT('USERENV', 'MODULE') FROM dual
    UNION ALL SELECT 'application', '3', SYS_CONTEXT('USERENV', 'ACTION') FROM dual
    UNION ALL SELECT 'application', '4', SYS_CONTEXT('USERENV', 'CLIENT_INFO') FROM dual
    UNION ALL SELECT 'context', namespace || '.' || attribute, value FROM session_context
    UNION ALL SELECT 'role', role, NULL FROM session_roles
    ORDER BY 1, 2";

/// Which parameters of statements have to be LOBs, as what `RETURNING` put there was too long
/// for anything else before.
#[derive(Default)]
pub struct Places(Mutex<HashMap<String, BTreeSet<usize>>>);

impl Places {
    pub fn of(&self, sql: &str) -> BTreeSet<usize> {
        self.lock().get(sql).cloned().unwrap_or_default()
    }

    pub fn learn(&self, sql: &str, place: usize) {
        self.lock().entry(sql.to_owned()).or_default().insert(place);
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, BTreeSet<usize>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The types for long lists before Oracle 12.1. They belong to the database, so what one connection
/// asked about them is right for all.
#[derive(Default)]
struct Lists(Mutex<HashMap<&'static str, ObjectType>>);

impl Lists {
    fn lock(&self) -> MutexGuard<'_, HashMap<&'static str, ObjectType>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct Manager {
    config: Config,
    /// When tables may have changed last.
    changed: Mutex<Option<Instant>>,
    places: Arc<Places>,
    lists: Arc<Lists>,
    logins: Arc<Logins>,
}

impl Manager {
    /// A connection that doesn't count for the pool.
    pub async fn separate(&self) -> Result<Connection, oracle_thin::Error> {
        Connection::connect_with(self.config.clone()).await
    }

    pub fn expect_change(&self) {
        *self.changed.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }

    /// Whether `READ ONLY` may not see a table yet: Oracle only knows about when something
    /// happened, to a few seconds.
    pub fn changed_lately(&self) -> bool {
        const UNSURE: Duration = Duration::from_secs(5);
        let changed = *self.changed.lock().unwrap_or_else(PoisonError::into_inner);
        changed.is_some_and(|changed| changed.elapsed() < UNSURE)
    }
}

/// What a statement may do to the rest of the connection.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub enum Effect {
    Nothing,
    /// A block or a procedure, which can set variables of packages and change a [`Setting`].
    Packages,
    /// Something that can't be undone, or that nobody can look up.
    Unknown,
}

pub fn effect(statement: &Statement) -> Effect {
    if statement.is_about_rows() {
        return Effect::Nothing;
    }
    let says = |words: &[&str]| {
        let sql = statement.sql.to_ascii_lowercase();
        words.iter().any(|word| sql.contains(word))
    };
    let block = ["BEGIN", "DECLARE", "CALL"].iter().any(|word| statement.starts_with(word))
        || statement.sql.trim_start().starts_with("<<");
    if statement.starts_with("SET")
        || (statement.starts_with("ALTER") && says(&["session"]))
        || (statement.starts_with("CREATE") && says(&["private temporary"]))
        || (block && says(&["alter session", "dbms_lock", "temporary", "trace"]))
    {
        Effect::Unknown
    } else if block {
        Effect::Packages
    } else {
        Effect::Nothing
    }
}

/// Reads `oracle://user:password@host:1521/service?pool_max=20`.
fn parse(url: &str) -> Result<(Config, usize)> {
    let bad = |why: &str| Error::Unsupported(format!("the URL of the database {why}"));
    let rest = url.strip_prefix("oracle://");
    let rest = rest.ok_or_else(|| bad("isn't like oracle://user:password@host:1521/service"))?;
    let (rest, options) = rest.split_once('?').unwrap_or((rest, ""));
    let (login, address) = rest.rsplit_once('@').ok_or_else(|| bad("needs a user"))?;
    let (user, password) = login.split_once(':').unwrap_or((login, ""));
    let decode = |text: &str| {
        let text = percent_decode_str(text).decode_utf8();
        text.map(String::from).map_err(|_| bad("has a part that isn't UTF-8 text"))
    };
    let (host, service) = address.split_once('/').ok_or_else(|| bad("needs a service"))?;
    let address = format!("{host}/{}", decode(service)?);
    let config: Config = address.parse().map_err(|_| bad("needs a host and a service"))?;
    let mut config = config.credentials(decode(user)?, decode(password)?);
    let mut most = 20;
    #[cfg(feature = "tls")]
    let mut tls: Option<oracle_thin::TlsConfig> = None;
    for option in options.split('&').filter(|option| !option.is_empty()) {
        let (name, value) = option.split_once('=').unwrap_or((option, ""));
        let value = decode(value)?;
        match (name, &*value) {
            ("pool_max", _) => {
                most = value.parse().ok().filter(|most| *most > 0).ok_or_else(|| {
                    Error::Unsupported(format!("`pool_max={value}` needs a number above zero"))
                })?;
            }
            ("connect_timeout", _) => {
                let seconds = value.parse().map_err(|_| {
                    Error::Unsupported(format!("`connect_timeout={value}` needs seconds"))
                })?;
                config = config.connect_timeout(Duration::from_secs(seconds));
            }
            // The older name for a database.
            ("sid", _) => config.service = ServiceMethod::Sid(value),
            #[cfg(feature = "tls")]
            ("tls", "true") => {
                if tls.is_none() {
                    tls = Some(oracle_thin::TlsConfig::new().map_err(Error::other)?);
                }
            }
            #[cfg(feature = "tls")]
            ("tls_certificates", path) => {
                tls = Some(oracle_thin::TlsConfig::from_pem_file(path).map_err(Error::other)?);
            }
            ("tls", "false") => {}
            #[cfg(not(feature = "tls"))]
            ("tls" | "tls_certificates", _) => {
                return Err(Error::Unsupported(format!("`{name}` needs the feature `tls`")));
            }
            _ => return Err(Error::Unsupported(format!("`{option}` isn't an option"))),
        }
    }
    #[cfg(feature = "tls")]
    if let Some(tls) = tls {
        config = config.tls(tls);
    }
    Ok((config, most))
}

/// A pool for a URL. It connects when first used.
pub fn pool(url: &str) -> Result<Pool> {
    let (config, most) = parse(url)?;
    Ok(pool_with(config, most))
}

/// A pool for another user of the same server.
pub fn sibling(url: &str, user: &str, password: &str) -> Result<Pool> {
    let (config, most) = parse(url)?;
    Ok(pool_with(config.credentials(user, password), most))
}

pub fn pool_with(config: Config, most: usize) -> Pool {
    let settings = SETTINGS.iter();
    let config = settings.fold(config, |config, (name, value)| config.session(*name, *value));
    let config = config.inline_lobs(true).statement_cache_size(STATEMENTS);
    let pool = Pool::builder(Manager {
        config,
        changed: Mutex::new(None),
        places: Arc::default(),
        lists: Arc::default(),
        logins: Arc::default(),
    })
    .max_size(most.max(1))
    // The latest one has the statements that are in use, and the others can rest.
    .queue_mode(managed::QueueMode::Lifo);
    pool.build().expect("only timeouts need a runtime")
}

/// Closes the connections that nobody uses, so that the server knows at once.
pub async fn close(pool: &Pool) {
    let unused = pool.retain(|_, _| false).removed;
    pool.close();
    let connections = unused.into_iter().map(|server| server.connection);
    for connection in connections.chain(pool.manager().logins.unused()) {
        let _ = connection.close().await;
    }
}

impl managed::Manager for Manager {
    type Type = Server;
    type Error = oracle_thin::Error;

    async fn create(&self) -> Result<Server, oracle_thin::Error> {
        let connection = self.logins.connection(&self.config).await?;
        let version = connection.server_version();
        if version < [11, 2, 0, 0, 0] {
            let [version, release, ..] = version;
            let message =
                format!("Queria needs Oracle 11.2 or newer, and this is {version}.{release}");
            return Err(oracle_thin::Error::Config(message));
        }
        Ok(Server {
            connection,
            before: None,
            form: Form::of(version),
            places: Arc::clone(&self.places),
            lists: Arc::clone(&self.lists),
        })
    }

    async fn recycle(&self, server: &mut Server, metrics: &Metrics) -> RecycleResult<Self::Error> {
        /// After this, a firewall or an administrator may have ended the connection without
        /// anybody telling.
        const REST: Duration = Duration::from_secs(60);
        if server.connection.is_closed() {
            return Err(RecycleError::message("the server closed the connection"));
        }
        if metrics.last_used() > REST {
            server.connection.ping().await?;
        }
        Ok(())
    }
}

impl Server {
    /// A long list as the parameter that [`Form`] has written.
    pub async fn list(&self, kind: Kind, values: Vec<Value>) -> Result<Wire> {
        let Some((name, _)) = dialect::list(kind, &values).filter(|_| *self.form == Form::Before12)
        else {
            return to_oracle(Value::Array(values));
        };
        let known = self.lists.lock().get(name).cloned();
        let ty = match known {
            Some(ty) => ty,
            None => {
                let ty = self.connection.object_type(&format!("SYS.{name}")).await;
                let ty = ty.map_err(convert::error)?;
                self.lists.lock().insert(name, ty.clone());
                ty
            }
        };
        let texts = name == "ODCIVARCHAR2LIST";
        let item = |value| match to_oracle(value)? {
            Wire::Float(v) => {
                let message = format!("{v} can't be in a list of more than 1000 values");
                Err(Error::Unsupported(message))
            }
            Wire::Date(date) | Wire::Timestamp(date) if texts => Ok(date.to_string().into()),
            item => Ok(item),
        };
        let items = values.into_iter().map(item).collect::<Result<Vec<_>>>()?;
        ty.list(items).map(Wire::Object).map_err(convert::error)
    }

    /// Remembers what a block could change, as Oracle doesn't tell what it was afterwards.
    pub async fn expect_changes(&mut self) -> Result<(), oracle_thin::Error> {
        if self.before.is_none() {
            self.before = Some(self.look().await?);
        }
        Ok(())
    }

    async fn look(&self) -> Result<Vec<Setting>, oracle_thin::Error> {
        let rows = self.connection.query(LOOK, ()).await?;
        let settings = rows.iter().map(|row| {
            let text =
                |column: usize| row.get::<Option<String>>(column).map(Option::unwrap_or_default);
            Ok(Setting { kind: text(0)?, name: text(1)?, value: text(2)? })
        });
        settings.collect()
    }

    /// Undoes what a block changed. Fails if something is left, which must not reach the next
    /// user.
    async fn restore(&self, before: &[Setting]) -> Result<(), oracle_thin::Error> {
        // This can't be seen, and every package starts over when it is used next.
        let sql = "BEGIN
                       EXECUTE IMMEDIATE 'ALTER SESSION SET ISOLATION_LEVEL = READ COMMITTED';
                       DBMS_SESSION.MODIFY_PACKAGE_STATE(DBMS_SESSION.REINITIALIZE);
                   END;";
        self.connection.execute(sql, &[]).await?;
        let now = self.look().await?;
        if now == before {
            return Ok(());
        }
        let lasts = |s: &&Setting| ![LANGUAGE, SESSION, APPLICATION].contains(&&*s.kind);
        if !now.iter().filter(lasts).eq(before.iter().filter(lasts)) {
            return Err(oracle_thin::Error::Closed);
        }
        // The language and the territory decide about the others, so they come first.
        for kind in [LANGUAGE, SESSION] {
            let changed = before.iter().filter(|s| s.kind == kind && !now.contains(s));
            let set = |s: &Setting| match &*s.name {
                "CURRENT_SCHEMA" | "EDITION" => {
                    format!(" {} = \"{}\"", s.name, s.value.replace('"', "\"\""))
                }
                _ => format!(" {} = '{}'", s.name, s.value.replace('\'', "''")),
            };
            // All of them, as changing the language changed more.
            let changes = if now.iter().any(|s| s.kind == LANGUAGE && !before.contains(s)) {
                before.iter().filter(|s| s.kind == kind && s.name != "EDITION").map(set).collect()
            } else {
                changed.map(set).collect::<String>()
            };
            if !changes.is_empty() {
                self.connection.execute(&format!("ALTER SESSION SET{changes}"), &[]).await?;
            }
        }
        let sql = "BEGIN
                       DBMS_SESSION.SET_IDENTIFIER(:1);
                       DBMS_APPLICATION_INFO.SET_MODULE(:2, :3);
                       DBMS_APPLICATION_INFO.SET_CLIENT_INFO(:4);
                   END;";
        let values = before.iter().filter(|s| s.kind == APPLICATION);
        let values: Vec<_> = values.map(|s| s.value.as_str().into()).collect();
        self.connection.execute(sql, &values).await?;
        if self.look().await? == before { Ok(()) } else { Err(oracle_thin::Error::Closed) }
    }

    /// Makes the connection like a new one: without a call that goes on or a transaction, and if a block ran, with the
    /// settings and packages from before.
    async fn clean(&mut self, effect: Effect) -> Result<(), oracle_thin::Error> {
        /// How long a server may take to stop a call that was cancelled. While it waits for a lock
        /// it doesn't listen, and then closing the connection is all that is left.
        const PATIENCE: Duration = Duration::from_secs(2);
        if self.connection.is_closed() {
            let recovers = tokio::time::timeout(PATIENCE, self.connection.recover()).await;
            recovers.map_err(|_| oracle_thin::Error::Timeout)??;
        }
        self.connection.rollback().await?;
        if effect > Effect::Nothing
            && let Some(before) = &self.before
        {
            self.restore(before).await?;
        }
        Ok(())
    }
}

/// A connection that doesn't go back to the pool if the cleaning ends in any unusual way,
/// such as a panic because the runtime has no timers, or the end of the runtime.
struct Unclean(Option<Object<Manager>>);

impl Drop for Unclean {
    fn drop(&mut self) {
        if let Some(server) = self.0.take() {
            drop(Object::take(server));
        }
    }
}

/// Gives a connection back after cleaning it, without anyone waiting for that.
pub fn clean_later(server: Object<Manager>, effect: Effect) {
    // From here on, as the runtime may end before it gets to this. Closing it undoes
    // everything too.
    let mut server = Unclean(Some(server));
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn(async move {
            let Some(inner) = &mut server.0 else { return };
            let cleaned = inner.clean(effect).await;
            if let Some(server) = server.0.take()
                && cleaned.is_err()
            {
                stop(server);
            }
        });
    }
}

/// Stops what a connection is doing and closes it.
pub fn stop(server: Object<Manager>) {
    let connection = Object::take(server).connection;
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn(connection.abort());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let ok = |url: &str| parse(url).unwrap();
        let (config, most) = ok("oracle://me:p%40ss@db:1522/orders");
        assert_eq!((config.host.as_str(), config.port, most), ("db", 1522, 20));
        assert_eq!(config.username, "me");
        assert_eq!(config.service, ServiceMethod::ServiceName("orders".to_owned()));
        let (config, most) = ok("oracle://me@db/x?pool_max=5&sid=XE&connect_timeout=3");
        assert_eq!((config.port, most), (1521, 5));
        assert_eq!(config.service, ServiceMethod::Sid("XE".to_owned()));
        for bad in [
            "postgres://me@db/x",
            "oracle://db/x",
            "oracle://me@db",
            "oracle://me@db/x?pool_max=0",
            "oracle://me@db/x?colour=red",
            "oracle://me@db/x?tls_certificates=/nowhere.pem",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert_eq!(pool("oracle://me@db/x?pool_max=3").unwrap().status().max_size, 3);
    }

    #[test]
    fn places_are_learned_once() {
        let places = Places::default();
        for _ in 0..2 {
            places.learn("a", 3);
        }
        assert_eq!(places.of("a").len(), 1);
        assert!(places.of("b").is_empty());
    }

    #[test]
    fn effects() {
        let effect = |sql: &str| effect(&Statement::new(sql.to_owned(), Vec::new()));
        for sql in ["SELECT 1 FROM dual", "CREATE TABLE a (b NUMBER)", "LOCK TABLE a IN SHARE MODE"]
        {
            assert_eq!(effect(sql), Effect::Nothing, "{sql}");
        }
        for sql in ["BEGIN a.b(:1); END;", "call a.b()", "<<again>> BEGIN NULL; END;"] {
            assert_eq!(effect(sql), Effect::Packages, "{sql}");
        }
        for sql in [
            "ALTER SESSION SET NLS_SORT = 'GERMAN'",
            "SET ROLE x",
            "BEGIN EXECUTE IMMEDIATE 'ALTER SESSION SET optimizer_mode = RULE'; END;",
            "CREATE PRIVATE TEMPORARY TABLE ora$ptt_a (b NUMBER)",
        ] {
            assert_eq!(effect(sql), Effect::Unknown, "{sql}");
        }
    }
}
