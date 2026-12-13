//! Bounded reuse of parsed statements by exact SQL text and parse context.
//!
//! A parse reads the SQL text and, through the type resolvers, the catalog as
//! seen from one database and search path. The context records all of them;
//! callers bypass the cache when a transaction-local catalog is in effect.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, OnceLock};

use super::RuntimeState;
use crate::sql::ast::ParsedStatement;

/// Statements longer than this are not retained: a large, unique write batch
/// would otherwise evict the repeated reads this cache exists for.
pub(crate) const MAX_CACHED_STATEMENT_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct StatementContext {
    pub(crate) database: String,
    pub(crate) search_path: Vec<String>,
    pub(crate) binding_revision: u64,
    pub(crate) schema_epoch: u64,
}

#[derive(Debug)]
pub(crate) struct CachedStatement {
    sql: Box<str>,
    context: StatementContext,
    parsed: ParsedStatement,
    fingerprint: OnceLock<u64>,
}

impl CachedStatement {
    pub(crate) fn parsed(&self) -> &ParsedStatement {
        &self.parsed
    }

    /// The plan-cache fingerprint, computed once per cached statement.
    pub(crate) fn fingerprint(&self) -> u64 {
        *self
            .fingerprint
            .get_or_init(|| crate::runtime::sql_fingerprint(&self.parsed))
    }
}

#[derive(Debug, Default)]
pub(super) struct StatementCacheState {
    entries: HashMap<u64, Arc<CachedStatement>>,
}

fn statement_hash(sql: &str, context: &StatementContext) -> u64 {
    let mut hasher = DefaultHasher::new();
    sql.hash(&mut hasher);
    context.hash(&mut hasher);
    hasher.finish()
}

impl RuntimeState {
    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub(crate) fn statement_cache_lookup(
        &self,
        sql: &str,
        context: &StatementContext,
    ) -> Option<Arc<CachedStatement>> {
        let hash = statement_hash(sql, context);
        let cached = self
            .statement_cache
            .lock()
            .expect("statement cache")
            .entries
            .get(&hash)
            .filter(|entry| &*entry.sql == sql && entry.context == *context)
            .cloned();
        self.record_statement_cache_lookup(cached.is_some());
        cached
    }

    /// Retains `parsed` for `sql` under `context`, evicting one entry when full.
    ///
    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub(crate) fn statement_cache_store(
        &self,
        sql: &str,
        context: StatementContext,
        parsed: ParsedStatement,
    ) -> Arc<CachedStatement> {
        let entry = Arc::new(CachedStatement {
            sql: sql.into(),
            context,
            parsed,
            fingerprint: OnceLock::new(),
        });
        if sql.len() > MAX_CACHED_STATEMENT_BYTES {
            return entry;
        }
        let hash = statement_hash(sql, &entry.context);
        let max_entries = self.limits.plan_cache_entries.max(1);
        let mut cache = self.statement_cache.lock().expect("statement cache");
        if !cache.entries.contains_key(&hash) && cache.entries.len() >= max_entries {
            if let Some(victim) = cache.entries.keys().next().copied() {
                cache.entries.remove(&victim);
            }
        }
        cache.entries.insert(hash, Arc::clone(&entry));
        entry
    }

    /// # Panics
    ///
    /// Panics if an internal invariant required by this operation is violated.
    pub(crate) fn invalidate_statement_cache(&self) {
        self.statement_cache
            .lock()
            .expect("statement cache")
            .entries
            .clear();
    }
}
