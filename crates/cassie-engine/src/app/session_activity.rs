//! What each connection does, for `pg_stat_activity`, `pg_blocking_pids` and
//! `pg_stat_statements` (#2073).

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::{Arc, OnceLock, Weak};
use std::time::Instant;

use parking_lot::Mutex;

use cassie_runtime::backend_wait::{BackendWait, WaitGuard, WaitKind};

use super::statement_display::{normalized, shown, shows_text, WITHHELD};
use super::{Cassie, CassieSession, SessionTransactionStatus, TransactionUniqueWaits};
use crate::executor::QueryError;
use crate::sql::ast::QueryStatement;
use crate::types::{SqlArray, Value};

/// The most statement shapes whose totals are kept.
const TOTALS: usize = 1_024;
/// The most memory that the totals take.
const TOTALS_BYTES: usize = 1024 * 1024;

/// The connections of a server and the totals of their statements.
#[derive(Debug, Default)]
pub(crate) struct ActivityRegistry {
    backends: Mutex<BTreeMap<i32, Weak<SessionBackend>>>,
    totals: Mutex<Totals>,
    waits: OnceLock<Arc<TransactionUniqueWaits>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct StatementKey {
    pub(crate) database: String,
    pub(crate) user: String,
    pub(crate) query: String,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct StatementTotals {
    pub(crate) calls: u64,
    pub(crate) rows: u64,
    pub(crate) total_ms: f64,
    pub(crate) min_ms: f64,
    pub(crate) max_ms: f64,
}

impl ActivityRegistry {
    /// A registry that finds blockers in the waits that it comes with.
    pub(crate) fn with_waits() -> (Arc<Self>, Arc<TransactionUniqueWaits>) {
        let waits = Arc::<TransactionUniqueWaits>::default();
        let registry = Self {
            waits: OnceLock::from(Arc::clone(&waits)),
            ..Self::default()
        };
        (Arc::new(registry), waits)
    }

    /// The process ids of the sessions that `process_id` waits for.
    pub(crate) fn blocking(&self, process_id: i32) -> Vec<i32> {
        self.waits
            .get()
            .map_or_else(Vec::new, |waits| waits.blocking_backends(process_id))
    }

    /// Every connection in the order of its process id.
    pub(crate) fn snapshot(&self) -> Vec<BackendSnapshot> {
        let backends = self
            .backends
            .lock()
            .values()
            .filter_map(Weak::upgrade)
            .collect::<Vec<_>>();
        backends
            .into_iter()
            .filter_map(|backend| {
                let activity = backend.activity.lock().clone()?;
                let process_id = backend.wait.process_id();
                let wait = if self.blocking(process_id).is_empty() {
                    backend.wait.current().map(WaitKind::names)
                } else {
                    Some(("Lock", "transactionid"))
                };
                Some(BackendSnapshot {
                    process_id,
                    activity,
                    wait,
                })
            })
            .collect()
    }

    pub(crate) fn totals(&self) -> Vec<(StatementKey, StatementTotals)> {
        let mut totals = self
            .totals
            .lock()
            .by_key
            .iter()
            .map(|(key, totals)| (key.clone(), *totals))
            .collect::<Vec<_>>();
        totals.sort_by(|(left, _), (right, _)| left.query.cmp(&right.query));
        totals
    }

    fn count(&self, key: StatementKey, elapsed_ms: f64, rows: u64) {
        self.totals.lock().count(key, elapsed_ms, rows);
    }

    /// Adds further rows to a call that has been counted.
    fn extend(&self, key: &StatementKey, elapsed_ms: f64, rows: u64) {
        if let Some(totals) = self.totals.lock().by_key.get_mut(key) {
            totals.rows = totals.rows.saturating_add(rows);
            totals.total_ms += elapsed_ms;
        }
    }
}

/// Totals within [`TOTALS`] shapes and [`TOTALS_BYTES`].
#[derive(Debug, Default)]
struct Totals {
    by_key: HashMap<StatementKey, StatementTotals>,
    bytes: usize,
}

impl Totals {
    fn count(&mut self, key: StatementKey, elapsed_ms: f64, rows: u64) {
        if !self.by_key.contains_key(&key) {
            let bytes = key.bytes();
            while self.by_key.len() >= TOTALS || self.bytes + bytes > TOTALS_BYTES {
                if !self.remove_rarest() {
                    return;
                }
            }
            self.bytes += bytes;
        }
        let entry = self.by_key.entry(key).or_insert(StatementTotals {
            min_ms: f64::INFINITY,
            ..StatementTotals::default()
        });
        entry.calls += 1;
        entry.rows = entry.rows.saturating_add(rows);
        entry.total_ms += elapsed_ms;
        entry.min_ms = entry.min_ms.min(elapsed_ms);
        entry.max_ms = entry.max_ms.max(elapsed_ms);
    }

    /// Removes the shape with the fewest calls.
    fn remove_rarest(&mut self) -> bool {
        let rarest = self
            .by_key
            .iter()
            .min_by_key(|(_, totals)| totals.calls)
            .map(|(key, _)| key.clone());
        rarest.is_some_and(|key| {
            self.bytes -= key.bytes();
            self.by_key.remove(&key).is_some()
        })
    }
}

impl StatementKey {
    fn bytes(&self) -> usize {
        std::mem::size_of::<(Self, StatementTotals)>()
            + self.database.len()
            + self.user.len()
            + self.query.len()
    }
}

pub(crate) struct BackendSnapshot {
    pub(crate) process_id: i32,
    pub(crate) activity: Activity,
    pub(crate) wait: Option<(&'static str, &'static str)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BackendState {
    Active,
    Idle,
    IdleInTransaction,
    IdleInFailedTransaction,
}

impl BackendState {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Idle => "idle",
            Self::IdleInTransaction => "idle in transaction",
            Self::IdleInFailedTransaction => "idle in transaction (aborted)",
        }
    }
}

/// Times are microseconds since the epoch of PostgreSQL.
#[derive(Clone, Debug)]
pub(crate) struct Activity {
    pub(crate) database: String,
    pub(crate) user: String,
    pub(crate) application_name: String,
    pub(crate) client: Option<IpAddr>,
    pub(crate) backend_start: i64,
    pub(crate) transaction_start: Option<i64>,
    pub(crate) query_start: Option<i64>,
    pub(crate) state_change: i64,
    pub(crate) state: BackendState,
    pub(crate) query: String,
    running: Option<Running>,
}

#[derive(Clone, Debug)]
struct Running {
    started: Instant,
    /// The text that totals are kept under, for a statement that has any.
    shape: Option<String>,
    /// Whether the call has been counted.
    resumed: bool,
}

/// The connection of a session and its statement forks.
#[derive(Debug, Default)]
pub(crate) struct SessionBackend {
    wait: Arc<BackendWait>,
    activity: Mutex<Option<Activity>>,
    registry: OnceLock<Arc<ActivityRegistry>>,
}

impl SessionBackend {
    pub(crate) fn registry(&self) -> Option<&Arc<ActivityRegistry>> {
        self.registry.get()
    }
}

/// Keeps a connection in `pg_stat_activity`.
#[doc(hidden)]
#[derive(Debug)]
pub struct ActivityRegistration {
    registry: Arc<ActivityRegistry>,
    process_id: i32,
    backend: Weak<SessionBackend>,
}

impl Drop for ActivityRegistration {
    fn drop(&mut self) {
        let mut backends = self.registry.backends.lock();
        // The process id can belong to a later connection already.
        if backends
            .get(&self.process_id)
            .is_some_and(|backend| backend.ptr_eq(&self.backend))
        {
            backends.remove(&self.process_id);
        }
    }
}

fn now() -> i64 {
    crate::types::extended::temporal::session::current_timestamp()
}

/// `pg_blocking_pids`. A process id that names no waiting session has no blocker.
pub(crate) fn blocking_pids(
    args: &[Value],
    session: Option<&CassieSession>,
) -> Result<Value, QueryError> {
    let [argument] = args else {
        return Err(QueryError::General(
            "pg_blocking_pids expects one argument".to_owned(),
        ));
    };
    if argument.is_null() {
        return Ok(Value::Null);
    }
    let blocking = argument
        .as_i64()
        .and_then(|process_id| i32::try_from(process_id).ok())
        .zip(session.and_then(|session| session.backend().registry()))
        .map_or_else(Vec::new, |(process_id, registry)| {
            registry.blocking(process_id)
        });
    SqlArray::from_elements(
        blocking
            .into_iter()
            .map(|process_id| Value::Int64(i64::from(process_id)))
            .collect(),
    )
    .map(Value::Array)
    .map_err(QueryError::General)
}

impl Cassie {
    /// Shows the authenticated connection of `session` until the result is
    /// dropped. The session has its process id already.
    #[doc(hidden)]
    #[must_use]
    pub fn register_activity(
        &self,
        session: &CassieSession,
        client: Option<IpAddr>,
    ) -> ActivityRegistration {
        let backend = session.backend();
        let started = now();
        *backend.activity.lock() = Some(Activity {
            database: session
                .current_database()
                .unwrap_or(&self.default_database)
                .to_owned(),
            user: session.user.clone(),
            application_name: session.setting("application_name").unwrap_or_default(),
            client,
            backend_start: started,
            transaction_start: None,
            query_start: None,
            state_change: started,
            state: BackendState::Idle,
            query: String::new(),
            running: None,
        });
        // A session belongs to one server, so a second value is the same one.
        let _ = backend.registry.set(Arc::clone(&self.activity));
        let process_id = backend.wait.process_id();
        let backend = Arc::downgrade(backend);
        self.activity
            .backends
            .lock()
            .insert(process_id, backend.clone());
        ActivityRegistration {
            registry: Arc::clone(&self.activity),
            process_id,
            backend,
        }
    }
}

impl CassieSession {
    #[doc(hidden)]
    pub fn set_backend_pid(&self, process_id: i32) {
        self.backend().wait.set_process_id(process_id);
    }

    #[must_use]
    pub fn backend_pid(&self) -> i32 {
        self.backend().wait.process_id()
    }

    /// The process id and the current wait of the connection.
    #[doc(hidden)]
    #[must_use]
    pub fn backend_wait(&self) -> Arc<BackendWait> {
        Arc::clone(&self.backend().wait)
    }

    pub(crate) fn begin_wait(&self, kind: WaitKind) -> WaitGuard {
        self.backend().wait.begin(kind)
    }

    /// Shows `sql` as the running statement of the connection.
    #[doc(hidden)]
    pub fn statement_started(&self, statement: &QueryStatement, sql: &str) {
        self.show_statement(sql, shows_text(statement), false);
    }

    /// Shows a statement whose earlier rows the client has already.
    #[doc(hidden)]
    pub fn statement_resumed(&self, statement: &QueryStatement, sql: &str) {
        self.show_statement(sql, shows_text(statement), true);
    }

    /// Shows a COPY, BACKUP or RESTORE that streams over the connection.
    #[doc(hidden)]
    pub fn stream_started(&self, sql: &str) {
        let copies = sql
            .split_ascii_whitespace()
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case("copy"));
        self.show_statement(sql, copies, false);
    }

    fn show_statement(&self, sql: &str, shows: bool, resumed: bool) {
        let backend = self.backend();
        if backend.registry.get().is_none() {
            return;
        }
        let application_name = self.setting("application_name").unwrap_or_default();
        let query = if shows {
            shown(sql)
        } else {
            WITHHELD.to_owned()
        };
        let shape = shows.then(|| normalized(sql));
        let continues = self.is_transaction_active();
        let started = now();
        if let Some(activity) = backend.activity.lock().as_mut() {
            activity.application_name = application_name;
            if !continues {
                activity.transaction_start = None;
            }
            activity.transaction_start.get_or_insert(started);
            activity.query_start = Some(started);
            activity.state_change = started;
            activity.state = BackendState::Active;
            activity.query = query;
            activity.running = Some(Running {
                started: Instant::now(),
                shape,
                resumed,
            });
        }
    }

    /// Counts the running statement, which has completed with `rows` rows.
    #[doc(hidden)]
    pub fn statement_completed(&self, rows: u64) {
        let backend = self.backend();
        let Some(registry) = backend.registry.get() else {
            return;
        };
        let finished = backend.activity.lock().as_mut().and_then(|activity| {
            let running = activity.running.take()?;
            let key = StatementKey {
                database: activity.database.clone(),
                user: activity.user.clone(),
                query: running.shape?,
            };
            let elapsed_ms = running.started.elapsed().as_secs_f64() * 1_000.0;
            Some((key, elapsed_ms, running.resumed))
        });
        match finished {
            Some((key, elapsed_ms, false)) => registry.count(key, elapsed_ms, rows),
            Some((key, elapsed_ms, true)) => registry.extend(&key, elapsed_ms, rows),
            None => {}
        }
    }

    /// Shows that the connection waits for its client.
    #[doc(hidden)]
    pub fn statement_ended(&self, status: SessionTransactionStatus) {
        if let Some(activity) = self.backend().activity.lock().as_mut() {
            activity.state = match status {
                SessionTransactionStatus::Idle => BackendState::Idle,
                SessionTransactionStatus::InTransaction => BackendState::IdleInTransaction,
                SessionTransactionStatus::Failed => BackendState::IdleInFailedTransaction,
            };
            if activity.state == BackendState::Idle {
                activity.transaction_start = None;
            }
            activity.running = None;
            activity.state_change = now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ActivityRegistry, StatementKey, TOTALS};

    fn key(query: String) -> StatementKey {
        StatementKey {
            database: "postgres".to_owned(),
            user: "root".to_owned(),
            query,
        }
    }

    /// Refs #2073.
    #[test]
    fn should_replace_the_rarest_statement_when_the_totals_are_full() {
        // Arrange
        let registry = ActivityRegistry::default();
        for number in 0..TOTALS {
            registry.count(key(format!("SELECT {number}")), 1.0, 1);
            if number != 7 {
                registry.count(key(format!("SELECT {number}")), 3.0, 1);
            }
        }

        // Act
        registry.count(key("SELECT new".to_owned()), 1.0, 1);
        let totals = registry.totals();

        // Assert
        let has = |query: &str| totals.iter().any(|(key, _)| key.query == query);
        assert_eq!(totals.len(), TOTALS);
        assert!(has("SELECT new") && !has("SELECT 7"));
        let (_, first) = totals
            .iter()
            .find(|(key, _)| key.query == "SELECT 0")
            .expect("a frequent statement");
        assert_eq!((first.calls, first.rows), (2, 2));
        assert!(first.min_ms < first.max_ms);
    }
}
