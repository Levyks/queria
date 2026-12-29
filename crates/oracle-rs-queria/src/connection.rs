use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use lru::LruCache;
use tokio::sync::{Mutex, MutexGuard};

use crate::buffer::{Output, text};
use crate::capabilities::Capabilities;
use crate::config::Config;
use crate::date;
use crate::error::{Error, OracleError, Result};
use crate::handshake;
use crate::lob::{Lob, Operation};
use crate::reply::{Asked, Reply, message, utf16};
use crate::request::{self, Execute, function};
use crate::statement::{self, Parsed, StatementKind};
use crate::value::{ColumnInfo, Declared, OracleType, Row, Value, declare};
use crate::wire::Wire;

/// How many rows a query returns at first.
const FIRST_ROWS: u32 = 100;

/// What a statement did.
#[derive(Clone, Debug)]
pub struct QueryResult {
    pub columns: Arc<[ColumnInfo]>,
    /// The first rows of a query.
    pub rows: Vec<Row>,
    /// How many rows were inserted, changed or deleted.
    pub rows_affected: u64,
    /// More rows are waiting, see [`Connection::fetch_more`].
    pub has_more_rows: bool,
    /// What was put into each [`Value::Out`]: one value, or for `RETURNING` one for each row.
    pub outputs: Vec<Vec<Value>>,
    /// The statement made a procedure, trigger or the like, but it can't run. The view
    /// `user_errors` tells why.
    pub compilation_errors: bool,
    /// The rest of the rows.
    rest: Option<Rest>,
}

/// Where the rows of a query go on.
#[derive(Clone, Debug)]
struct Rest {
    run: Arc<Run>,
    /// How many rows came before.
    given: u64,
    /// The last of them. The server leaves out what is the same in the next one.
    last: Option<Row>,
}

/// One run of a query. As long as a result refers to it, its rows can be fetched.
#[derive(Debug)]
struct Run {
    cursor: u16,
    columns: Arc<[ColumnInfo]>,
    /// How many rows the server gave out.
    given: AtomicU64,
}

impl QueryResult {
    fn new(reply: Reply, run: Option<Arc<Run>>) -> Self {
        let rest = run.map(|run| {
            let more = reply.rows.len() as u64;
            let given = run.given.fetch_add(more, Ordering::Relaxed) + more;
            Rest { run, given, last: reply.rows.last().or(reply.before.as_ref()).cloned() }
        });
        QueryResult {
            has_more_rows: rest.is_some(),
            rest,
            columns: reply.columns,
            rows: reply.rows,
            rows_affected: reply.end.rows,
            outputs: reply.outputs,
            compilation_errors: reply.end.compilation_errors,
        }
    }
}

/// A connection to a database.
///
/// Nothing is saved until [`commit`](Self::commit), as always in Oracle. Calls at the same
/// time wait for each other.
///
/// Dropping the future of a call leaves the connection in the middle of it. It can't be used
/// any more then, which [`is_closed`](Self::is_closed) tells, and [`abort`](Self::abort) makes
/// the server stop.
///
/// ```no_run
/// # async fn run() -> oracle_rs::Result<()> {
/// use oracle_rs::{Config, Connection};
///
/// let config = Config::new("localhost", 1521, "FREEPDB1", "user", "password");
/// let connection = Connection::connect_with_config(config).await?;
/// let result = connection.query("SELECT name FROM meters WHERE id = :1", &["m1".into()]).await?;
/// for row in &result.rows {
///     println!("{:?}", row[0].as_str());
/// }
/// # Ok(())
/// # }
/// ```
pub struct Connection(Mutex<Inner>);

/// Where a call is.
#[derive(Clone, Copy, PartialEq)]
enum State {
    Idle,
    /// Part of a message may be on its way.
    Sending,
    /// The server works, or its answer is arriving.
    Waiting,
}

struct Inner {
    wire: Wire,
    caps: Capabilities,
    state: State,
    sequence: u8,
    in_transaction: bool,
    inline_lobs: bool,
    /// The statements that the server has ready, by their text.
    statements: Option<LruCache<Box<str>, Cached>>,
    /// Runs of statements that aren't among them any more, but may have rows that somebody wants.
    open: Vec<(u16, Weak<Run>)>,
    /// Statements to forget, which is told with the next call.
    unused: Vec<u16>,
    /// Those that the server was told with a call that isn't over.
    closing: Vec<u16>,
    /// The number of the statement that a call is about, or 0.
    running: u16,
    /// How many statements may still be open without anybody knowing their number, as the answer
    /// with it was given up.
    lost: u32,
    /// How many minutes the zone of the database is ahead of UTC, once somebody needed it.
    zone: Option<i16>,
    /// Temporary LOBs that somebody has to free.
    lobs: u32,
}

/// A statement that ran before.
struct Cached {
    parsed: Parsed,
    /// The number the server gave it, or 0.
    cursor: u16,
    declared: Vec<Declared>,
    columns: Arc<[ColumnInfo]>,
    /// The columns as the server described them, if it was told to send some as something else.
    described: Option<Arc<[ColumnInfo]>>,
    /// The last time it ran, while a result has rows left.
    run: Weak<Run>,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection").finish_non_exhaustive()
    }
}

impl Connection {
    /// `address` is like `localhost:1521/FREEPDB1`.
    pub async fn connect(address: &str, username: &str, password: &str) -> Result<Self> {
        let config: Config = address.parse()?;
        Self::connect_with_config(config.credentials(username, password)).await
    }

    pub async fn connect_with_config(config: Config) -> Result<Self> {
        let (wire, caps) = handshake::connect(&config).await?;
        let size = std::num::NonZeroUsize::new(config.statement_cache_size);
        Ok(Connection(Mutex::new(Inner {
            wire,
            caps,
            state: State::Idle,
            // Logging in took the first two.
            sequence: 2,
            in_transaction: false,
            inline_lobs: config.inline_lobs,
            statements: size.map(LruCache::new),
            open: Vec::new(),
            unused: Vec::new(),
            closing: Vec::new(),
            running: 0,
            lost: 0,
            zone: None,
            lobs: 0,
        })))
    }

    /// Whether it can't be used any more: it failed, a call was cancelled halfway, or the server
    /// closed it. A server that is gone without a word is only noticed by a call, such as
    /// [`ping`](Self::ping).
    pub fn is_closed(&self) -> bool {
        // Whoever has the lock is using it.
        self.0.try_lock().is_ok_and(|mut inner| inner.state != State::Idle || inner.wire.is_stale())
    }

    /// Makes the server stop a call that was cancelled, after which the connection can be used
    /// again. What the call did, if anything, belongs to the transaction. Without such a call, this
    /// does nothing.
    ///
    /// Fails if that isn't possible, or after many such calls, and then the connection stays
    /// closed. A server that waits for a lock doesn't listen, so give this a time limit.
    pub async fn recover(&self) -> Result<()> {
        self.0.lock().await.recover().await
    }

    async fn ready(&self) -> Result<MutexGuard<'_, Inner>> {
        let inner = self.0.lock().await;
        if inner.state == State::Idle { Ok(inner) } else { Err(Error::Closed) }
    }

    /// Whether something was changed or locked that isn't saved yet, as the server said with
    /// its last answer. Not while a call is running.
    pub fn in_transaction(&self) -> bool {
        self.0.try_lock().is_ok_and(|inner| inner.in_transaction)
    }

    /// Runs a query and returns its first 100 rows. The parameters are written `:1`, `:2` and so
    /// on, or have names, which count in the order they appear.
    pub async fn query(&self, sql: &str, params: &[Value]) -> Result<QueryResult> {
        self.execute(sql, params).await
    }

    /// Runs any statement.
    pub async fn execute(&self, sql: &str, params: &[Value]) -> Result<QueryResult> {
        self.execute_batch(sql, &[params.to_vec()]).await
    }

    /// Runs a statement once for each list of parameters, in one trip to the server, or in one
    /// for each if it is a block that fills parameters. If one fails, the ones before it have
    /// worked. A query can't have several.
    pub async fn execute_batch(&self, sql: &str, rows: &[Vec<Value>]) -> Result<QueryResult> {
        if rows.is_empty() {
            return Err(Error::Data("a batch needs at least one list of parameters".to_owned()));
        }
        if rows.len() > 1 && StatementKind::of(sql) == StatementKind::Query {
            return Err(Error::Data("a query runs with one list of parameters".to_owned()));
        }
        self.ready().await?.execute(sql, rows).await
    }

    /// The next rows of a query, for the latest result of it. They are the ones after that,
    /// whatever else ran meanwhile.
    pub async fn fetch_more(&self, result: &QueryResult, rows: u32) -> Result<QueryResult> {
        self.ready().await?.fetch_more(result, rows).await
    }

    pub async fn commit(&self) -> Result<()> {
        self.ready().await?.simple(function::COMMIT).await
    }

    pub async fn rollback(&self) -> Result<()> {
        self.ready().await?.simple(function::ROLLBACK).await
    }

    /// Asks the server for a sign of life.
    pub async fn ping(&self) -> Result<()> {
        self.ready().await?.simple(function::PING).await
    }

    /// Reads a LOB: the whole of a `BLOB` as bytes, and of a `CLOB` as text.
    pub async fn read_lob(&self, lob: &Lob) -> Result<Value> {
        self.ready().await?.read_lob(lob).await
    }

    /// Makes a LOB that lasts until [`free_lob`](Self::free_lob) or the end of the session,
    /// for using a text or bytes of any length as a parameter.
    pub async fn create_lob(&self, content: &Value) -> Result<Lob> {
        self.ready().await?.create_lob(content).await
    }

    pub async fn free_lob(&self, lob: Lob) -> Result<()> {
        self.ready().await?.free_lob(&lob).await
    }

    /// Logs off, after undoing what wasn't saved.
    pub async fn close(self) -> Result<()> {
        let mut inner = self.0.into_inner();
        let result = if inner.state == State::Idle { inner.log_off().await } else { Ok(()) };
        inner.wire.shut_down().await;
        result
    }

    /// Makes the server stop what it is doing for this connection, and closes it. Everything
    /// that wasn't saved is undone.
    pub async fn abort(self) {
        let mut inner = self.0.into_inner();
        match inner.state {
            State::Idle => {
                let _ = inner.log_off().await;
            }
            State::Waiting => {
                let _ = inner.wire.send_break().await;
            }
            // Half a message is of no use, and the server undoes everything when the
            // connection breaks.
            State::Sending => return,
        }
        inner.wire.shut_down().await;
    }
}

impl Inner {
    fn sequence(&mut self) -> u8 {
        self.sequence = self.sequence.checked_add(1).unwrap_or(1);
        self.sequence
    }

    /// See [`Connection::recover`].
    async fn recover(&mut self) -> Result<()> {
        /// Servers allow 300 open statements by default.
        const MOST_LOST: u32 = 50;
        // The LOBs of a call that nobody knows any more would stay until the end.
        if self.state == State::Sending || self.state == State::Waiting && self.lobs > 0 {
            return Err(Error::Closed);
        }
        if self.state == State::Idle {
            return Ok(());
        }
        // Only until everything is as it should be.
        self.state = State::Sending;
        let mut reply = Reply::new(self.caps, Asked::Nothing, [].into());
        self.wire.stop(&mut reply).await?;
        if self.running == 0 && reply.end.cursor == 0 {
            self.lost += 1;
            if self.lost > MOST_LOST {
                return Err(Error::Closed);
            }
        }
        self.in_transaction = reply.end.in_transaction;
        // The server may not have come to closing these, and doing it again is harmless before
        // another statement gets one of the numbers.
        let closing = std::mem::take(&mut self.closing);
        // It may name one that is ready for later, and that isn't sure to work any more.
        let running = std::mem::take(&mut self.running);
        for cursor in closing.into_iter().chain([running, reply.end.cursor]) {
            self.close(cursor);
        }
        self.state = State::Idle;
        self.simple(function::PING).await
    }

    /// Has a statement closed with the next call, and doesn't use it again.
    fn close(&mut self, cursor: u16) {
        if let Some(statements) = &mut self.statements {
            let found = statements.iter().find(|(_, s)| s.cursor == cursor);
            if let Some(sql) = found.map(|(sql, _)| sql.clone()) {
                statements.pop(&sql);
            }
        }
        self.open.retain(|(open, _)| *open != cursor);
        if cursor != 0 && !self.unused.contains(&cursor) {
            self.unused.push(cursor);
        }
    }

    /// Closes a statement, or keeps it as long as somebody may want more of its rows.
    fn retire(&mut self, cursor: u16, run: Weak<Run>) {
        if run.strong_count() > 0 {
            self.open.push((cursor, run));
        } else if cursor != 0 {
            self.unused.push(cursor);
        }
    }

    /// Starts a message, with what the server should know before.
    fn message(&mut self) -> Output {
        let unused = &mut self.unused;
        self.open.retain(|(cursor, run)| {
            let wanted = run.strong_count() > 0;
            unused.extend((!wanted).then_some(*cursor));
            wanted
        });
        let mut out = Output::default();
        if !self.unused.is_empty() {
            let sequence = self.sequence();
            request::close_cursors(&mut out, &self.caps, sequence, &self.unused);
            self.closing = std::mem::take(&mut self.unused);
        }
        out
    }

    /// Sends a message and waits for the answer.
    async fn round(&mut self, message: Output, reply: &mut Reply) -> Result<()> {
        self.state = State::Sending;
        self.wire.send(&message.0).await?;
        self.state = State::Waiting;
        self.wire.receive(reply).await?;
        while std::mem::take(&mut reply.flushes) {
            self.state = State::Sending;
            self.wire.send(&[message::FLUSH_OUT_BINDS]).await?;
            self.state = State::Waiting;
            self.wire.receive(reply).await?;
        }
        self.state = State::Idle;
        self.closing.clear();
        self.in_transaction = reply.end.in_transaction;
        Ok(())
    }

    async fn log_off(&mut self) -> Result<()> {
        // It would save what was changed.
        if self.in_transaction {
            self.simple(function::ROLLBACK).await?;
        }
        self.simple(function::LOG_OFF).await
    }

    async fn simple(&mut self, function: u8) -> Result<()> {
        let mut out = self.message();
        let sequence = self.sequence();
        request::call(&mut out, &self.caps, function, sequence);
        let mut reply = Reply::new(self.caps, Asked::Nothing, [].into());
        self.round(out, &mut reply).await?;
        reply.end.error.map_or(Ok(()), |e| Err(Error::Oracle(e)))
    }

    async fn execute(&mut self, sql: &str, rows: &[Vec<Value>]) -> Result<QueryResult> {
        let cached = self.statements.as_mut().and_then(|statements| statements.pop(sql));
        let mut statement = cached.unwrap_or_else(|| Cached {
            parsed: statement::parse(sql),
            cursor: 0,
            declared: Vec::new(),
            columns: [].into(),
            described: None,
            run: Weak::new(),
        });
        if statement.run.strong_count() > 0 {
            // Running it again would take away the rows that are left.
            self.start_over(&mut statement);
        }
        let fills = rows[0].iter().any(|value| matches!(value, Value::Out(..)));
        let block = statement.parsed.kind == StatementKind::PlSql;
        let result = if block && fills && rows.len() > 1 {
            self.one_by_one(sql, &mut statement, rows).await
        } else {
            self.run(sql, &mut statement, rows).await
        };
        let keeps = statement.cursor != 0 && statement.parsed.kind != StatementKind::Ddl;
        match &mut self.statements {
            Some(statements) if keeps => {
                if let Some((_, old)) = statements.push(sql.into(), statement) {
                    self.retire(old.cursor, old.run);
                }
            }
            _ => self.retire(statement.cursor, statement.run),
        }
        result
    }

    /// Lets go of what the server has for a statement, so that it is parsed anew.
    fn start_over(&mut self, statement: &mut Cached) {
        let cursor = std::mem::take(&mut statement.cursor);
        self.retire(cursor, std::mem::take(&mut statement.run));
        statement.described = None;
    }

    /// The server can't fill the parameters of a block for several lists.
    async fn one_by_one(
        &mut self,
        sql: &str,
        statement: &mut Cached,
        rows: &[Vec<Value>],
    ) -> Result<QueryResult> {
        let mut all = self.run(sql, statement, &rows[..1]).await?;
        for (worked, row) in rows.iter().enumerate().skip(1) {
            let next = self.run(sql, statement, std::slice::from_ref(row)).await;
            let next = next.map_err(|e| match e {
                Error::Oracle(e) => {
                    Error::Oracle(OracleError { worked, rows_affected: all.rows_affected, ..e })
                }
                other => other,
            })?;
            all.rows_affected += next.rows_affected;
            for (values, more) in all.outputs.iter_mut().zip(next.outputs) {
                values.extend(more);
            }
        }
        Ok(all)
    }

    async fn run(
        &mut self,
        sql: &str,
        statement: &mut Cached,
        rows: &[Vec<Value>],
    ) -> Result<QueryResult> {
        let query = statement.parsed.kind == StatementKind::Query;
        let ran_before = statement.cursor != 0;
        let result = self.run_once(sql, statement, rows).await;
        let changed = match &result {
            Err(Error::Outdated) => true,
            // The columns aren't the ones that were declared last time.
            Err(Error::Oracle(e)) => query && ran_before && matches!(e.code, 932 | 1007),
            // Something in the answer can't be read, and the rest of it is still on its way.
            Err(Error::Data(problem)) if self.state == State::Waiting => {
                if query {
                    let _ = self.recover().await;
                    return result;
                }
                // The statement did its work, but nobody knows what that was.
                return Err(Error::Data(format!(
                    "{problem}. The connection is closed, so nothing of its transaction is saved"
                )));
            }
            _ => false,
        };
        if !changed {
            return result;
        }
        // Nothing was read yet, so it can start over.
        self.recover().await?;
        self.start_over(statement);
        self.run_once(sql, statement, rows).await
    }

    async fn run_once(
        &mut self,
        sql: &str,
        statement: &mut Cached,
        rows: &[Vec<Value>],
    ) -> Result<QueryResult> {
        let (params, kind) = (statement.parsed.params, statement.parsed.kind);
        if let Some(row) = rows.iter().find(|row| row.len() != params) {
            let has = row.len();
            return Err(Error::Data(format!("the statement has {params} parameters, not {has}")));
        }
        let mut declared = Vec::with_capacity(params);
        for param in 0..params {
            // A NULL without a type is of the one that the last value had.
            let before = statement.declared.get(param).copied();
            declared.push(declare(rows, param)?.or(before).unwrap_or(Declared::NULL));
        }
        let query = kind == StatementKind::Query;
        let mut both = statement.declared.iter().zip(&declared);
        if query && statement.cursor != 0 && both.any(|(before, now)| before.ty != now.ty) {
            // Its columns may have other types now, which the server wouldn't tell.
            self.start_over(statement);
        }
        let binds = statement.parsed.binds.iter();
        let filled: Vec<_> = binds.map(|param| matches!(rows[0][*param], Value::Out(..))).collect();
        // A block that fills something needs the declarations each time.
        let fills = kind == StatementKind::PlSql && filled.contains(&true);
        let known = statement.cursor != 0
            && !fills
            && statement.declared.len() == declared.len()
            && statement.declared.iter().zip(&declared).all(|(known, new)| known.covers(*new));
        if known {
            declared.clone_from(&statement.declared);
        }
        let parsed = &statement.parsed;
        let mut places = Vec::new();
        for (param, _) in parsed.binds.iter().zip(&filled).filter(|(_, filled)| **filled) {
            let ty = declared[*param].ty;
            if !ty.can_be_filled() {
                return Err(Error::Data(format!("a statement can't fill a {ty:?}")));
            }
            places.push(place(*param, declared[*param]));
        }
        if kind != StatementKind::PlSql
            && filled.iter().enumerate().any(|(i, filled)| *filled != (i >= parsed.sent))
        {
            let message = "each parameter after `RETURNING ... INTO` has to be a `Value::Out`, \
                           and no other";
            return Err(Error::Data(message.to_owned()));
        }
        let asked = match kind {
            StatementKind::Query => Asked::Rows { most: FIRST_ROWS },
            StatementKind::PlSql => {
                let numbers = parsed.binds.iter().map(|param| param + 1);
                Asked::Filled { places, filled: numbers.zip(filled).collect() }
            }
            _ if places.is_empty() => Asked::Nothing,
            _ => Asked::Returned(places),
        };

        let mut out = self.message();
        let sequence = self.sequence();
        let execute = Execute {
            sql,
            parsed,
            cursor: statement.cursor,
            rows,
            declared: &declared,
            known,
            define: None,
            prefetch: FIRST_ROWS,
        };
        if let Err(e) = execute.write(&mut out, &self.caps, sequence) {
            // The server wasn't told about these.
            self.unused.append(&mut self.closing);
            return Err(e);
        }
        let mut reply = Reply::new(self.caps, asked, Arc::clone(&statement.columns));
        reply.runs_again = statement.cursor != 0;
        reply.described = statement.described.take().filter(|_| statement.cursor != 0);
        let cursor = std::mem::take(&mut statement.cursor);
        self.running = cursor;
        self.round(out, &mut reply).await?;
        self.running = 0;
        let cursor = if reply.end.cursor == 0 { cursor } else { reply.end.cursor };
        let more = self.check(&mut reply, cursor, query)?;

        statement.cursor = cursor;
        statement.declared = declared;
        statement.described = reply.described.take();
        if query {
            reply.end.rows = 0;
        }
        if query
            && statement.described.is_none()
            && reply.columns.iter().any(|c| c.oracle_type.is_lob())
        {
            return self.define_lobs(sql, statement, &reply.columns).await;
        }
        self.result(statement, reply, more && query).await
    }

    /// Makes the result of a statement that ran.
    async fn result(
        &mut self,
        statement: &mut Cached,
        reply: Reply,
        more: bool,
    ) -> Result<QueryResult> {
        statement.columns = Arc::clone(&reply.columns);
        let run = more.then(|| {
            let columns = Arc::clone(&reply.columns);
            Arc::new(Run { cursor: statement.cursor, columns, given: AtomicU64::new(0) })
        });
        statement.run = run.as_ref().map(Arc::downgrade).unwrap_or_default();
        let mut result = QueryResult::new(reply, run);
        self.complete(&mut result).await?;
        Ok(result)
    }

    /// Does what is left to do for the values of an answer: gets the LOBs that were too large to
    /// come with their row, and those in outputs, which never have their contents. And a
    /// `TIMESTAMP WITH LOCAL TIME ZONE` comes in the zone of the database, without saying so.
    async fn complete(&mut self, result: &mut QueryResult) -> Result<()> {
        let is_local = |column: &ColumnInfo| column.oracle_type == OracleType::TimestampLtz;
        if result.columns.iter().any(is_local) && !result.rows.is_empty() {
            let ahead = self.database_zone().await?;
            for row in &mut result.rows {
                for (value, column) in row.values.iter_mut().zip(&*result.columns) {
                    if let Value::Timestamp(at) = value
                        && is_local(column)
                    {
                        at.go_back(ahead);
                    }
                }
            }
        }
        if !self.inline_lobs {
            return Ok(());
        }
        if result.columns.iter().any(|c| c.oracle_type.is_lob()) {
            for value in result.rows.iter_mut().flat_map(|row| &mut row.values) {
                if let Value::Lob(lob) = value {
                    *value = self.read_lob(&lob.clone()).await?;
                }
            }
        }
        let outputs = self.complete_outputs(&mut result.outputs).await;
        if outputs.is_err() {
            // The statement did its work, but nobody will know. So it must not be saved.
            self.state = State::Waiting;
        }
        outputs
    }

    async fn database_zone(&mut self) -> Result<i16> {
        if let Some(zone) = self.zone {
            return Ok(zone);
        }
        let result = Box::pin(self.execute("SELECT DBTIMEZONE FROM dual", &[vec![]])).await?;
        let name = result.rows.first().and_then(|row| row[0].as_str()).unwrap_or_default();
        let zone = date::offset(name).ok_or_else(|| {
            Error::Data(format!(
                "the time zone of the database is `{name}`, so a TIMESTAMP WITH LOCAL TIME ZONE \
                 can only be read as `CAST(... AS TIMESTAMP WITH TIME ZONE)`"
            ))
        })?;
        self.zone = Some(zone);
        Ok(zone)
    }

    async fn complete_outputs(&mut self, outputs: &mut [Vec<Value>]) -> Result<()> {
        for value in outputs.iter_mut().flatten() {
            if let Value::Lob(lob) = value {
                let lob = lob.clone();
                let temporary = lob.is_temporary();
                self.lobs += u32::from(temporary);
                *value = self.read_lob(&lob).await?;
                if temporary {
                    self.free_lob(&lob).await?;
                }
            }
        }
        Ok(())
    }

    /// Turns the error of an answer into one. Returns whether a query has more rows.
    fn check(&mut self, reply: &mut Reply, cursor: u16, query: bool) -> Result<bool> {
        /// For everything else it is an error, such as of a trigger that looked for a row.
        const NO_MORE_ROWS: u32 = 1403;
        match reply.end.error.take() {
            None => Ok(true),
            Some(e) if query && e.code == NO_MORE_ROWS => Ok(false),
            Some(e) => {
                self.close(cursor);
                Err(Error::Oracle(e))
            }
        }
    }

    /// Says how LOBs should arrive, and gets the first rows. The server remembers it for the next
    /// time the statement runs.
    async fn define_lobs(
        &mut self,
        sql: &str,
        statement: &mut Cached,
        described: &Arc<[ColumnInfo]>,
    ) -> Result<QueryResult> {
        let columns = defined(described, self.inline_lobs);
        let mut out = self.message();
        let sequence = self.sequence();
        let execute = Execute {
            sql,
            parsed: &statement.parsed,
            cursor: statement.cursor,
            rows: &[],
            declared: &[],
            known: false,
            define: Some(&columns),
            prefetch: FIRST_ROWS,
        };
        execute.write(&mut out, &self.caps, sequence)?;
        let mut reply = Reply::new(self.caps, Asked::Rows { most: FIRST_ROWS }, columns);
        let cursor = std::mem::take(&mut statement.cursor);
        self.round(out, &mut reply).await?;
        let more = self.check(&mut reply, cursor, true)?;
        statement.cursor = cursor;
        statement.described = Some(Arc::clone(described));
        reply.end.rows = 0;
        self.result(statement, reply, more).await
    }

    async fn fetch_more(&mut self, result: &QueryResult, rows: u32) -> Result<QueryResult> {
        let Some(Rest { run, given, last }) = &result.rest else {
            let reply = Reply::new(self.caps, Asked::Nothing, Arc::clone(&result.columns));
            return Ok(QueryResult::new(reply, None));
        };
        let is_it = |other: &Weak<Run>| std::ptr::eq(other.as_ptr(), Arc::as_ptr(run));
        let known = self.open.iter().any(|(_, open)| is_it(open))
            || self.statements.iter().flat_map(LruCache::iter).any(|(_, s)| is_it(&s.run));
        if !known || run.given.load(Ordering::Relaxed) != *given {
            let message = "these aren't the latest rows of a query that is open on this connection";
            return Err(Error::Data(message.to_owned()));
        }
        let mut out = self.message();
        let sequence = self.sequence();
        request::call(&mut out, &self.caps, function::FETCH, sequence);
        let most = rows.max(1);
        out.number(run.cursor);
        out.number(most);
        let mut reply = Reply::new(self.caps, Asked::Rows { most }, Arc::clone(&run.columns));
        reply.before.clone_from(last);
        // If nobody waits for these rows, they are lost, and the ones after them must not be taken
        // for them.
        self.running = run.cursor;
        if let Err(e) = self.round(out, &mut reply).await {
            if let Error::Data(_) = e {
                let _ = self.recover().await;
            }
            return Err(e);
        }
        self.running = 0;
        let more = self.check(&mut reply, run.cursor, true)?;
        reply.end.rows = 0;
        let mut next = QueryResult::new(reply, more.then(|| Arc::clone(run)));
        self.complete(&mut next).await?;
        Ok(next)
    }

    async fn lob(&mut self, operation: Operation, locator: &[u8], data: &[u8]) -> Result<Reply> {
        let mut out = self.message();
        let sequence = self.sequence();
        request::call(&mut out, &self.caps, function::LOB, sequence);
        operation.write(&mut out, locator, data);
        let asked = Asked::Lob { operation, locator: locator.len() };
        let mut reply = Reply::new(self.caps, asked, [].into());
        self.round(out, &mut reply).await?;
        reply.end.error.take().map_or(Ok(reply), |e| Err(Error::Oracle(e)))
    }

    async fn read_lob(&mut self, lob: &Lob) -> Result<Value> {
        let data = if lob.size == 0 {
            Vec::new()
        } else {
            let read = Operation::Read { offset: 1, amount: lob.size };
            self.lob(read, &lob.locator, &[]).await?.lob_data
        };
        match lob.ty {
            OracleType::Blob => Ok(Value::Bytes(data)),
            _ if lob.is_utf16() => utf16(&data).map(Value::String),
            _ => text(data).map(Value::String),
        }
    }

    async fn free_lob(&mut self, lob: &Lob) -> Result<()> {
        self.lob(Operation::FreeTemporary, &lob.locator, &[]).await?;
        self.lobs = self.lobs.saturating_sub(1);
        Ok(())
    }

    async fn create_lob(&mut self, content: &Value) -> Result<Lob> {
        let ty = match content {
            Value::String(_) => OracleType::Clob,
            Value::Bytes(_) => OracleType::Blob,
            _ => return Err(Error::Data("a LOB has a text or bytes".to_owned())),
        };
        self.lobs += 1;
        let locator = self.lob(Operation::CreateTemporary(ty), &[0; 40], &[]).await?.locator;
        let mut lob = Lob { locator: locator.into(), ty, size: 0 };
        let wide: Vec<u8>;
        let (data, size) = match content {
            Value::String(text) if lob.is_utf16() => {
                wide = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
                (&wide[..], wide.len() / 2)
            }
            Value::String(text) => (text.as_bytes(), text.encode_utf16().count()),
            Value::Bytes(bytes) => (&bytes[..], bytes.len()),
            _ => (&[][..], 0),
        };
        if !data.is_empty() {
            let write = Operation::Write { offset: 1 };
            lob.locator = self.lob(write, &lob.locator, data).await?.locator.into();
        }
        lob.size = size as u64;
        Ok(lob)
    }
}

/// Says how much of each LOB should come with its row. A server only sends rows with one after it
/// was told.
pub(crate) fn defined(described: &[ColumnInfo], inline_lobs: bool) -> Arc<[ColumnInfo]> {
    /// The most that servers offer.
    const MOST: u32 = 0x200_0000;
    /// Many rows come at once, and all of them have to fit in memory. A longer one is worth a
    /// trip of its own.
    const USUAL: u32 = 0x4_0000;
    let columns = described.iter().cloned().map(|column| match column.oracle_type {
        // It can't be read in any other way.
        OracleType::Json => ColumnInfo { size: MOST, ..column },
        OracleType::Clob | OracleType::Blob => {
            ColumnInfo { size: if inline_lobs { USUAL } else { 0 }, ..column }
        }
        _ => column,
    });
    columns.collect()
}

pub(crate) fn place(param: usize, declared: Declared) -> ColumnInfo {
    ColumnInfo {
        name: format!(":{}", param + 1),
        oracle_type: declared.ty,
        precision: 0,
        scale: 0,
        nullable: true,
        // A locator comes without a part of what it is for.
        size: if declared.ty.is_lob() { 0 } else { declared.size },
        national: false,
    }
}
