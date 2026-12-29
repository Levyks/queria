use std::sync::Arc;

use lru::LruCache;
use tokio::sync::{Mutex, MutexGuard};

use crate::buffer::{Output, text};
use crate::capabilities::Capabilities;
use crate::config::Config;
use crate::date;
use crate::error::{Error, Result};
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
    /// The number the server gave to the statement.
    pub cursor_id: u16,
    /// What was put into each [`Value::Out`]: one value, or for `RETURNING` one for each row.
    pub outputs: Vec<Vec<Value>>,
    /// The statement made a procedure, trigger or the like, but it can't run. The view
    /// `user_errors` tells why.
    pub compilation_errors: bool,
    /// The last row, when more are waiting. The server leaves out what is the same in the next.
    last: Option<Row>,
}

impl QueryResult {
    fn new(reply: Reply, cursor_id: u16, has_more_rows: bool) -> Self {
        QueryResult {
            last: reply.rows.last().filter(|_| has_more_rows).cloned(),
            columns: reply.columns,
            rows: reply.rows,
            rows_affected: reply.end.rows,
            has_more_rows,
            cursor_id,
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
        /// Servers allow 300 open statements by default.
        const MOST_LOST: u32 = 50;
        let mut inner = self.0.lock().await;
        // The LOBs of a call that nobody knows any more would stay until the end.
        if inner.state == State::Sending || inner.state == State::Waiting && inner.lobs > 0 {
            return Err(Error::Closed);
        }
        if inner.state == State::Idle {
            return Ok(());
        }
        // Only until everything is as it should be.
        inner.state = State::Sending;
        let mut reply = Reply::new(inner.caps, Asked::Nothing, [].into());
        inner.wire.stop(&mut reply).await?;
        if inner.running == 0 && reply.end.cursor == 0 {
            inner.lost += 1;
            if inner.lost > MOST_LOST {
                return Err(Error::Closed);
            }
        }
        inner.in_transaction = reply.end.in_transaction;
        // It may name one that is ready for later, and that isn't sure to work any more.
        let running = std::mem::take(&mut inner.running);
        inner.forget(running);
        inner.forget(reply.end.cursor);
        // The server may not have come to closing the others, and doing it again is harmless
        // before another statement gets one of the numbers.
        let mut unused = std::mem::take(&mut inner.closing);
        unused.append(&mut inner.unused);
        unused.extend([running, reply.end.cursor]);
        unused.retain(|cursor| *cursor != 0);
        unused.sort_unstable();
        unused.dedup();
        inner.unused = unused;
        inner.state = State::Idle;
        inner.simple(function::PING).await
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

    /// Runs a statement once for each list of parameters, in one trip to the server. If one
    /// fails, the ones before it have worked.
    pub async fn execute_batch(&self, sql: &str, rows: &[Vec<Value>]) -> Result<QueryResult> {
        if rows.is_empty() {
            return Err(Error::Data("a batch needs at least one list of parameters".to_owned()));
        }
        self.ready().await?.execute(sql, rows).await
    }

    /// The next rows of a query, which start after the ones returned before.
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

    /// Starts a message, with what the server should know before.
    fn message(&mut self) -> Output {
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
        let ran_before = cached.is_some();
        let mut statement = cached.unwrap_or_else(|| Cached {
            parsed: statement::parse(sql),
            cursor: 0,
            declared: Vec::new(),
            columns: [].into(),
            described: None,
        });
        let mut result = self.run(sql, &mut statement, rows).await;
        if ran_before
            && self.state == State::Idle
            && statement.parsed.kind == StatementKind::Query
            // The columns aren't the ones that were declared last time.
            && let Err(Error::Oracle(e)) = &result
            && matches!(e.code, 932 | 1007)
        {
            result = self.run(sql, &mut statement, rows).await;
        }
        if statement.cursor != 0 {
            let evicted = match &mut self.statements {
                Some(statements) if statement.parsed.kind != StatementKind::Ddl => {
                    statements.push(sql.into(), statement).map(|(_, evicted)| evicted)
                }
                _ => Some(statement),
            };
            // One that still has rows to fetch is closed later, when others need the place.
            if self.statements.is_some() || !result.as_ref().is_ok_and(|r| r.has_more_rows) {
                self.unused.extend(evicted.map(|e| e.cursor).filter(|cursor| *cursor != 0));
            }
        }
        result
    }

    async fn run(
        &mut self,
        sql: &str,
        statement: &mut Cached,
        rows: &[Vec<Value>],
    ) -> Result<QueryResult> {
        let parsed = &statement.parsed;
        if let Some(row) = rows.iter().find(|row| row.len() != parsed.params) {
            let (has, needs) = (row.len(), parsed.params);
            return Err(Error::Data(format!("the statement has {needs} parameters, not {has}")));
        }
        let declared = (0..parsed.params).map(|param| declare(rows, param));
        let mut declared = declared.collect::<Result<Vec<_>>>()?;
        let known = statement.cursor != 0
            && statement.declared.len() == declared.len()
            && statement.declared.iter().zip(&declared).all(|(known, new)| known.covers(*new));
        if known {
            declared.clone_from(&statement.declared);
        }
        let is_output = |param: &usize| {
            let value = rows.first().and_then(|row| row.get(*param));
            matches!(value, Some(Value::Out(..)))
        };
        let places: Vec<_> = (parsed.binds.iter())
            .filter(|param| is_output(param))
            .map(|param| place(*param, declared[*param]))
            .collect();
        let returning = parsed.kind == StatementKind::Dml;
        if returning && places.len() != parsed.binds.len() - parsed.sent {
            let message = "each parameter after `RETURNING ... INTO` has to be a `Value::Out`, \
                           and no other";
            return Err(Error::Data(message.to_owned()));
        }
        let asked = match parsed.kind {
            StatementKind::Query => Asked::Rows,
            _ if places.is_empty() => Asked::Nothing,
            _ => Asked::Outputs { places, returning },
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
        execute.write(&mut out, &self.caps, sequence)?;
        let mut reply = Reply::new(self.caps, asked, Arc::clone(&statement.columns));
        reply.runs_again = statement.cursor != 0;
        reply.described = statement.described.take().filter(|_| statement.cursor != 0);
        let cursor = std::mem::take(&mut statement.cursor);
        self.running = cursor;
        self.round(out, &mut reply).await?;
        self.running = 0;
        let cursor = if reply.end.cursor == 0 { cursor } else { reply.end.cursor };
        let has_more_rows = self.check(&mut reply, cursor)?;

        statement.cursor = cursor;
        statement.declared = declared;
        statement.described = reply.described.take();
        let query = statement.parsed.kind == StatementKind::Query;
        let mut result = QueryResult::new(reply, cursor, has_more_rows && query);
        if query {
            result.rows_affected = 0;
            if statement.described.is_none()
                && result.columns.iter().any(|c| c.oracle_type.is_lob())
            {
                result = self.define_lobs(sql, statement, &result.columns).await?;
            }
        }
        statement.columns = Arc::clone(&result.columns);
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
    fn check(&mut self, reply: &mut Reply, cursor: u16) -> Result<bool> {
        const NO_MORE_ROWS: u32 = 1403;
        match reply.end.error.take() {
            None => Ok(true),
            Some(e) if e.code == NO_MORE_ROWS => Ok(false),
            Some(e) => {
                if cursor != 0 {
                    self.unused.push(cursor);
                }
                Err(Error::Oracle(e))
            }
        }
    }

    /// How much of a LOB should come with its row. A server only sends rows with one after it
    /// was told.
    fn with_row(&self, ty: OracleType) -> u32 {
        /// The most that servers offer.
        const MOST: u32 = 0x200_0000;
        if self.inline_lobs || ty == OracleType::Json { MOST } else { 0 }
    }

    /// Says how LOBs should arrive, and gets the first rows. The server remembers it for the next
    /// time the statement runs.
    async fn define_lobs(
        &mut self,
        sql: &str,
        statement: &mut Cached,
        described: &Arc<[ColumnInfo]>,
    ) -> Result<QueryResult> {
        let columns: Arc<[ColumnInfo]> = (described.iter().cloned())
            .map(|mut column| {
                if column.oracle_type.is_lob() {
                    column.size = self.with_row(column.oracle_type);
                }
                column
            })
            .collect();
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
        let mut reply = Reply::new(self.caps, Asked::Rows, columns);
        let cursor = std::mem::take(&mut statement.cursor);
        self.round(out, &mut reply).await?;
        let has_more_rows = self.check(&mut reply, cursor)?;
        statement.cursor = cursor;
        statement.described = Some(Arc::clone(described));
        Ok(QueryResult { rows_affected: 0, ..QueryResult::new(reply, cursor, has_more_rows) })
    }

    async fn fetch_more(&mut self, result: &QueryResult, rows: u32) -> Result<QueryResult> {
        if !result.has_more_rows {
            let reply = Reply::new(self.caps, Asked::Rows, Arc::clone(&result.columns));
            return Ok(QueryResult::new(reply, result.cursor_id, false));
        }
        let mut out = self.message();
        let sequence = self.sequence();
        request::call(&mut out, &self.caps, function::FETCH, sequence);
        out.number(result.cursor_id);
        out.number(rows.max(1));
        let mut reply = Reply::new(self.caps, Asked::Rows, Arc::clone(&result.columns));
        reply.before.clone_from(&result.last);
        self.round(out, &mut reply).await?;
        match self.check(&mut reply, 0) {
            Ok(more) => {
                let mut next = QueryResult::new(reply, result.cursor_id, more);
                self.complete(&mut next).await?;
                Ok(next)
            }
            Err(e) => {
                self.forget(result.cursor_id);
                Err(e)
            }
        }
    }

    /// Doesn't use a statement again after it failed.
    fn forget(&mut self, cursor: u16) {
        let Some(statements) = &mut self.statements else { return };
        let sql = statements.iter().find(|(_, s)| s.cursor == cursor).map(|(sql, _)| sql.clone());
        if let Some(statement) = sql.and_then(|sql| statements.pop(&sql)) {
            self.unused.push(statement.cursor);
        }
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

fn place(param: usize, declared: Declared) -> ColumnInfo {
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
