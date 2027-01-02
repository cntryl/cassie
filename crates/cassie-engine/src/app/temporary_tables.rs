//! Temporary tables: ordinary tables in a schema `pg_temp_N` that belongs to one
//! session. The schema is first in the search order of its session, and its tables
//! are dropped when the session ends and when the server starts.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;

use super::{Cassie, CassieSession, QueryStatement, SessionTransactionStatus};
use crate::catalog::{is_temporary_schema, parse_name, ParsedName};
use crate::sql::ast::{ParsedStatement, TemporaryTableEnd};
use cassie_runtime::CassieError;

#[cfg(test)]
#[path = "temporary_tables_tests.rs"]
pub(super) mod tests;

/// A schema of an ended session, with its database.
type Abandoned = Arc<Mutex<Vec<(String, String)>>>;

/// Hands out the schemas and collects those that a session left behind.
#[derive(Debug, Default)]
pub(crate) struct TemporarySchemas {
    last: AtomicU64,
    abandoned: Abandoned,
}

/// The temporary tables of one session.
#[derive(Debug)]
pub(crate) struct TemporaryTables {
    database: String,
    schema: String,
    /// Whether the session has created a temporary table.
    used: AtomicBool,
    /// Whether a statement may have written since the last end of a transaction.
    touched: AtomicBool,
    /// Whether `DISCARD` asked for the tables to go.
    discarded: AtomicBool,
    /// The statements that run inside each other.
    depth: AtomicUsize,
    /// The tables that a commit empties or drops, by storage identity.
    at_commit: Mutex<Vec<(u64, TemporaryTableEnd)>>,
    abandoned: Option<Abandoned>,
}

impl Drop for TemporaryTables {
    fn drop(&mut self) {
        if let Some(abandoned) = self.abandoned.take() {
            if *self.used.get_mut() {
                let schema = (
                    std::mem::take(&mut self.database),
                    std::mem::take(&mut self.schema),
                );
                abandoned.lock().push(schema);
            }
        }
    }
}

impl TemporaryTables {
    fn new(database: &str, schema: String, abandoned: Option<Abandoned>) -> Self {
        Self {
            database: database.to_owned(),
            schema,
            used: AtomicBool::new(false),
            touched: AtomicBool::new(false),
            discarded: AtomicBool::new(false),
            depth: AtomicUsize::new(0),
            at_commit: Mutex::default(),
            abandoned,
        }
    }

    pub(crate) fn schema(&self) -> &str {
        &self.schema
    }

    pub(crate) fn is_used(&self) -> bool {
        self.used.load(Ordering::Acquire)
    }
}

/// One statement of a session; the outermost one ends the temporary tables.
struct Running<'a>(&'a TemporaryTables);

impl<'a> Running<'a> {
    fn enter(tables: &'a TemporaryTables) -> (Self, bool) {
        let outermost = tables.depth.fetch_add(1, Ordering::AcqRel) == 0;
        (Self(tables), outermost)
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.depth.fetch_sub(1, Ordering::AcqRel);
    }
}

impl CassieSession {
    /// Gives the session its schema, which stays the same from then on.
    pub(super) fn attach_temporary_schema(&self, app: &Cassie) {
        self.temporary.get_or_init(|| {
            let schemas = &app.temporary_schemas;
            let number = schemas.last.fetch_add(1, Ordering::Relaxed) + 1;
            let database = self.current_database().unwrap_or(&app.default_database);
            let abandoned = Some(Arc::clone(&schemas.abandoned));
            TemporaryTables::new(database, format!("pg_temp_{number}"), abandoned)
        });
    }

    pub(crate) fn temporary_schema(&self) -> Option<&str> {
        self.temporary.get().map(TemporaryTables::schema)
    }

    /// The schema of the session once it has held a temporary table.
    pub(crate) fn used_temporary_schema(&self) -> Option<&str> {
        let tables = self.temporary.get().filter(|tables| tables.is_used())?;
        Some(tables.schema())
    }

    /// The search path as written, with the temporary schema at its end. A
    /// cached plan has the resolved path of `Cassie::binding_search_path`.
    pub(crate) fn cached_search_path(&self) -> Vec<String> {
        let mut path = self.search_path();
        path.extend(self.used_temporary_schema().map(str::to_owned));
        path
    }

    pub(super) fn discard_temporary_tables(&self) {
        if let Some(tables) = self.temporary.get() {
            tables.discarded.store(true, Ordering::Release);
        }
    }
}

impl Cassie {
    /// Runs one statement and then does what is due once no transaction is open:
    /// `ON COMMIT` and `DISCARD`.
    pub(super) fn with_temporary_tables<T>(
        &self,
        session: &CassieSession,
        parsed: ParsedStatement,
        run: impl FnOnce(ParsedStatement) -> Result<T, CassieError>,
    ) -> Result<T, CassieError> {
        #[cfg(test)]
        tests::inspect(&parsed.statement);
        let Some(tables) = session.temporary.get() else {
            return run(parsed);
        };
        let created = match &parsed.statement {
            QueryStatement::CreateTable(create) => create.temporary.map(|end| {
                tables.used.store(true, Ordering::Release);
                let name = create.table.parsed_name().map(|name| match name {
                    ParsedName::Unqualified(name)
                    | ParsedName::SchemaQualified { name, .. }
                    | ParsedName::DatabaseQualified { name, .. } => name,
                });
                (name.unwrap_or_default(), end)
            }),
            _ => None,
        };
        if !tables.is_used() {
            return run(parsed);
        }
        let before = created
            .as_ref()
            .and_then(|(name, _)| self.temporary_identity(session, tables, name));
        let (running, outermost) = Running::enter(tables);
        let writes = !reads_only(&parsed.statement);
        let result = run(parsed);
        if result.is_ok() {
            if let Some((name, end)) = created.filter(|_| before.is_none()) {
                if let Some(identity) = self.temporary_identity(session, tables, &name) {
                    if end != TemporaryTableEnd::Preserve {
                        tables.at_commit.lock().push((identity, end));
                    }
                }
            }
        }
        if writes {
            tables.touched.store(true, Ordering::Release);
        }
        drop(running);
        if outermost {
            self.end_temporary_transaction(session);
        }
        result
    }

    /// The storage identity of a temporary table, as the transaction sees it.
    fn temporary_identity(
        &self,
        session: &CassieSession,
        tables: &TemporaryTables,
        name: &str,
    ) -> Option<u64> {
        let overlay = session.transaction_catalog_overlay();
        let catalog = overlay.as_ref().unwrap_or(&self.publication_catalog);
        let name = crate::catalog::canonical_relation_name(&tables.database, tables.schema(), name);
        catalog
            .exists(&name)
            .then(|| catalog.collection_storage_id(&name))
            .flatten()
    }

    /// Does what is due when no transaction is open. The transaction has ended, so
    /// a failure is not one of its statements: the work stays due.
    #[doc(hidden)]
    pub fn end_temporary_transaction(&self, session: &CassieSession) {
        let Some(tables) = session.temporary.get().filter(|tables| tables.is_used()) else {
            return;
        };
        if tables.depth.load(Ordering::Acquire) == 0 {
            self.end_transaction_of(session, tables);
        }
    }

    /// `COMMIT AND CHAIN`: ends the transaction within the statement.
    pub(super) fn end_chained_temporary_transaction(&self, session: &CassieSession) {
        if let Some(tables) = session.temporary.get().filter(|tables| tables.is_used()) {
            tables.touched.store(true, Ordering::Release);
            self.end_transaction_of(session, tables);
        }
    }

    /// After a `COPY`, which does not run as a statement.
    #[doc(hidden)]
    pub fn end_temporary_copy(&self, session: &CassieSession) {
        if let Some(tables) = session.temporary.get() {
            tables.touched.store(true, Ordering::Release);
        }
        self.end_temporary_transaction(session);
    }

    fn end_transaction_of(&self, session: &CassieSession, tables: &TemporaryTables) {
        if session.ready_for_query_status() != SessionTransactionStatus::Idle {
            return;
        }
        if tables.discarded.swap(false, Ordering::AcqRel) {
            tables.at_commit.lock().clear();
            if self
                .drop_temporary_schema(&tables.database, tables.schema())
                .is_err()
            {
                tables.discarded.store(true, Ordering::Release);
            }
            return;
        }
        if !tables.touched.swap(false, Ordering::AcqRel) {
            return;
        }
        let due = std::mem::take(&mut *tables.at_commit.lock());
        if due.is_empty() {
            return;
        }
        let owner = temporary_owner(&tables.database, tables.schema());
        let mut kept = Vec::new();
        for (identity, end) in due {
            let Some(name) = self
                .publication_catalog
                .collection_name_by_storage_id(identity)
            else {
                continue;
            };
            let name = quoted(&name);
            let (sql, stays) = match end {
                TemporaryTableEnd::Drop => (format!("DROP TABLE {name} CASCADE"), false),
                TemporaryTableEnd::DeleteRows => (format!("TRUNCATE {name} CASCADE"), true),
                TemporaryTableEnd::Preserve => continue,
            };
            let failed = self.execute_as_owner(&owner, &sql).is_err();
            if failed {
                tables.touched.store(true, Ordering::Release);
            }
            if stays || failed {
                kept.push((identity, end));
            }
        }
        tables.at_commit.lock().extend(kept);
    }

    /// Drops the temporary tables of the sessions that have ended.
    #[doc(hidden)]
    pub fn drop_abandoned_temporary_tables(&self) {
        let abandoned = std::mem::take(&mut *self.temporary_schemas.abandoned.lock());
        for (database, schema) in abandoned {
            if self.drop_temporary_schema(&database, &schema).is_err() {
                let mut later = self.temporary_schemas.abandoned.lock();
                later.push((database, schema));
            }
        }
    }

    /// Drops what an earlier process left behind. What cannot be dropped keeps its
    /// schema, whose number no new session gets.
    pub(super) fn drop_temporary_tables_at_startup(&self) {
        let mut schemas = Vec::new();
        for table in self.publication_catalog.list_collections_canonical() {
            let Ok(ParsedName::DatabaseQualified {
                database, schema, ..
            }) = parse_name(&table.name)
            else {
                continue;
            };
            if is_temporary_schema(&schema) {
                schemas.push((database, schema));
            }
        }
        schemas.sort_unstable();
        schemas.dedup();
        let last = schemas
            .iter()
            .filter_map(|(_, schema)| schema.rsplit('_').next()?.parse().ok())
            .max()
            .unwrap_or(0);
        self.temporary_schemas
            .last
            .fetch_max(last, Ordering::Relaxed);
        self.temporary_schemas.abandoned.lock().extend(schemas);
        self.drop_abandoned_temporary_tables();
    }

    /// Runs a statement in a transaction of its own, as a client does. A change
    /// published by another session meanwhile lets it start again.
    fn execute_as_owner(&self, owner: &CassieSession, sql: &str) -> Result<(), CassieError> {
        const ATTEMPTS: usize = 5;
        let mut result = Ok(());
        for _ in 0..ATTEMPTS {
            result = ["BEGIN", sql, "COMMIT"]
                .into_iter()
                .try_for_each(|sql| self.execute_sql(owner, sql, Vec::new()).map(|_| ()));
            if result.is_ok() {
                break;
            }
            owner.rollback_transaction();
        }
        result
    }

    fn drop_temporary_schema(&self, database: &str, schema: &str) -> Result<(), CassieError> {
        let prefix = crate::catalog::canonical_schema_name(database, schema) + ".";
        let tables = self
            .publication_catalog
            .list_collections_canonical()
            .into_iter()
            .filter(|table| table.name.starts_with(&prefix))
            .map(|table| quoted(&table.name))
            .collect::<Vec<_>>();
        if tables.is_empty() {
            return Ok(());
        }
        let owner = temporary_owner(database, schema);
        let sql = format!("DROP TABLE {} CASCADE", tables.join(", "));
        self.execute_as_owner(&owner, &sql)
    }
}

/// An administrator who has the temporary schema of another session.
fn temporary_owner(database: &str, schema: &str) -> CassieSession {
    let owner = CassieSession::new("root".to_owned(), Some(database.to_owned()));
    let _ = owner
        .temporary
        .set(TemporaryTables::new(database, schema.to_owned(), None));
    owner
}

/// A statement after which the temporary tables hold what they held before.
fn reads_only(statement: &QueryStatement) -> bool {
    match statement {
        QueryStatement::Select(select) => select.ctes.is_empty(),
        QueryStatement::Show(_) | QueryStatement::Set(_) => true,
        _ => false,
    }
}

/// `schema.name` of a stored table, as SQL text.
fn quoted(stored: &str) -> String {
    let quote = |part: &str| format!("\"{}\"", part.replace('"', "\"\""));
    match parse_name(stored) {
        Ok(
            ParsedName::DatabaseQualified { schema, name, .. }
            | ParsedName::SchemaQualified { schema, name },
        ) => format!("{}.{}", quote(&schema), quote(&name)),
        _ => quote(stored),
    }
}
