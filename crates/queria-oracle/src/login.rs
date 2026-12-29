//! Logging in takes Oracle much longer than most calls. If each call that is given up meanwhile
//! gave up its login too, the next one would start over, and a slow server would only see more
//! and more of them. So a login goes on by itself, and whoever needs a connection next gets it.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use oracle_rs::{Config, Connection, Error};
use tokio::sync::Notify;

#[derive(Default)]
pub struct Logins {
    state: Mutex<State>,
    /// Tells the waiting that the state changed.
    changed: Notify,
}

#[derive(Default)]
struct State {
    running: usize,
    waiting: usize,
    done: VecDeque<(Instant, Result<Connection, Error>)>,
}

impl Logins {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The connections that nobody waited for any more.
    pub fn unused(&self) -> Vec<Connection> {
        self.lock().done.drain(..).filter_map(|(_, result)| result.ok()).collect()
    }

    /// Waits for a login, and only starts one if the running ones aren't enough for everybody.
    pub async fn connection(self: &Arc<Self>, config: &Config) -> Result<Connection, Error> {
        let start = Instant::now();
        self.lock().waiting += 1;
        let _waiting = Waiting(self);
        loop {
            let mut changed = std::pin::pin!(self.changed.notified());
            // So that nothing is missed between looking and waiting.
            changed.as_mut().enable();
            {
                let mut state = self.lock();
                while let Some((at, result)) = state.done.pop_front() {
                    match result {
                        Ok(connection) if !connection.is_closed() => return Ok(connection),
                        // One from before may be about something that is long repaired.
                        Err(e) if at >= start => return Err(e),
                        _ => {}
                    }
                }
                if state.running < state.waiting {
                    state.running += 1;
                    let running = Running(Arc::clone(self));
                    let config = config.clone();
                    tokio::spawn(async move {
                        let result = Connection::connect_with_config(config).await;
                        running.0.lock().done.push_back((Instant::now(), result));
                    });
                }
            }
            changed.await;
        }
    }
}

struct Waiting<'a>(&'a Logins);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.lock().waiting -= 1;
    }
}

/// Also ends if the runtime does before the login.
struct Running(Arc<Logins>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.lock().running -= 1;
        self.0.changed.notify_waiters();
    }
}
