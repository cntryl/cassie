//! State one statement's execution controls share across clones, released
//! with the last clone so its reservations end with the statement.

use crate::controls::StatementWork;
use std::{sync::Arc, time::Instant};

#[derive(Clone, Copy, Debug, Default)]
pub struct OrderedJoinCounts {
    pub order_index_entries: usize,
    pub order_rows: usize,
    pub dimension_probes: usize,
    pub dimension_base_fetches: usize,
    pub intermediate_rows: usize,
    pub fully_joined_rows: usize,
    pub joined_rows: usize,
}

/// Logical entry visits and the path that ultimately supplied a page.
#[derive(Clone, Copy, Debug, Default)]
pub struct OrderedPage {
    pub entries: usize,
    pub rows: usize,
    pub path: &'static str,
    pub fallback: &'static str,
}

#[derive(Debug, Default)]
struct OrderedReadObservation {
    join: Option<OrderedJoinCounts>,
    proof: Option<(usize, &'static str)>,
    page: Option<OrderedPage>,
    column_vector_top_k: bool,
    hybrid_fallback: Option<&'static str>,
}

type ExecutorCache = parking_lot::Mutex<Option<Box<dyn std::any::Any + Send>>>;

#[derive(Debug, Default)]
pub struct StatementControlState {
    rest_deadline: Option<Instant>,
    // A plain SQL request needs neither the graph cache nor an EXPLAIN observer.
    executor: std::sync::OnceLock<Arc<ExecutorCache>>,
    typed_predicates: std::sync::OnceLock<Arc<ExecutorCache>>,
    ordered_join: Option<Arc<parking_lot::Mutex<OrderedReadObservation>>>,
    /// Shared with every derivation of the statement's controls.
    work: Arc<StatementWork>,
}

impl StatementControlState {
    fn executor(&self) -> &Arc<ExecutorCache> {
        self.executor.get_or_init(Arc::default)
    }

    fn typed_predicates(&self) -> &Arc<ExecutorCache> {
        self.typed_predicates.get_or_init(Arc::default)
    }

    #[must_use]
    pub fn new(rest_deadline: Option<Instant>) -> Self {
        Self {
            rest_deadline,
            ..Self::default()
        }
    }

    #[must_use]
    pub const fn rest_deadline(&self) -> Option<Instant> {
        self.rest_deadline
    }

    #[must_use]
    pub fn work(&self) -> &StatementWork {
        &self.work
    }

    #[must_use]
    pub fn observe_ordered_join(&self) -> Self {
        Self {
            rest_deadline: self.rest_deadline,
            executor: Arc::clone(self.executor()).into(),
            typed_predicates: Arc::clone(self.typed_predicates()).into(),
            ordered_join: Some(Arc::default()),
            work: Arc::clone(&self.work),
        }
    }

    #[must_use]
    pub fn captured_read(&self) -> Self {
        Self {
            rest_deadline: self.rest_deadline,
            executor: std::sync::OnceLock::new(),
            typed_predicates: std::sync::OnceLock::new(),
            ordered_join: self.ordered_join.clone(),
            work: Arc::clone(&self.work),
        }
    }

    pub fn record_order_proof(&self, visited: usize, reason: &'static str) {
        if let Some(slot) = &self.ordered_join {
            slot.lock().proof = Some((visited, reason));
        }
    }

    #[must_use]
    pub fn order_proof(&self) -> Option<(usize, &'static str)> {
        self.ordered_join
            .as_ref()
            .and_then(|slot| slot.lock().proof)
    }

    /// Why hybrid search left its indexed path, for `EXPLAIN ANALYZE`.
    pub fn record_hybrid_fallback(&self, reason: &'static str) {
        if let Some(slot) = &self.ordered_join {
            slot.lock().hybrid_fallback = Some(reason);
        }
    }

    pub fn begin_ordered_page(&self) {
        if let Some(slot) = &self.ordered_join {
            slot.lock().page = Some(OrderedPage {
                path: "collection_scan",
                fallback: "none",
                ..OrderedPage::default()
            });
        }
    }

    pub fn record_page_entries(&self, entries: usize) {
        if let Some(slot) = &self.ordered_join {
            if let Some(page) = &mut slot.lock().page {
                page.entries = page.entries.saturating_add(entries);
            }
        }
    }

    pub fn record_page_path(&self, path: &'static str, rows: usize, fallback: &'static str) {
        if let Some(slot) = &self.ordered_join {
            if let Some(page) = &mut slot.lock().page {
                page.path = path;
                page.rows = rows;
                page.fallback = fallback;
            }
        }
    }

    #[must_use]
    pub fn hybrid_fallback(&self) -> Option<&'static str> {
        self.ordered_join
            .as_ref()
            .and_then(|slot| slot.lock().hybrid_fallback)
    }

    #[must_use]
    pub fn ordered_page(&self) -> Option<OrderedPage> {
        self.ordered_join.as_ref().and_then(|slot| slot.lock().page)
    }

    pub fn record_column_vector_top_k(&self) {
        if let Some(slot) = &self.ordered_join {
            slot.lock().column_vector_top_k = true;
        }
    }

    #[must_use]
    pub fn column_vector_top_k_executed(&self) -> bool {
        self.ordered_join
            .as_ref()
            .is_some_and(|slot| slot.lock().column_vector_top_k)
    }

    pub fn record_ordered_join(&self, counts: OrderedJoinCounts) {
        if let Some(slot) = &self.ordered_join {
            slot.lock().join = Some(counts);
        }
    }

    #[must_use]
    pub fn ordered_join_counts(&self) -> Option<OrderedJoinCounts> {
        self.ordered_join.as_ref().and_then(|slot| slot.lock().join)
    }

    pub fn with_statement_state<R>(
        &self,
        visit: impl FnOnce(&mut Option<Box<dyn std::any::Any + Send>>) -> R,
    ) -> R {
        visit(&mut self.executor().lock())
    }

    pub fn with_typed_predicate_state<R>(
        &self,
        visit: impl FnOnce(&mut Option<Box<dyn std::any::Any + Send>>) -> R,
    ) -> R {
        visit(&mut self.typed_predicates().lock())
    }
}

#[cfg(test)]
#[path = "statement_tests.rs"]
mod tests;
