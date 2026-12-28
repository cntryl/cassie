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

/// Work from one retained scalar join, before downstream SQL operators.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct ScalarJoinWork {
    pub operator: &'static str,
    pub left_rows: usize,
    pub right_rows: usize,
    pub matched_rows: usize,
    pub output_rows: usize,
}

#[derive(Debug, Default)]
enum ScalarJoinObservation {
    #[default]
    Unobserved,
    Single(ScalarJoinWork),
    Ambiguous,
}

/// Logical entry visits and the path that ultimately supplied a page.
#[derive(Clone, Copy, Debug, Default)]
pub struct OrderedPage {
    pub entries: usize,
    pub rows: usize,
    pub path: &'static str,
    pub fallback: &'static str,
}

/// How the filtered reads of one table found their rows.
#[derive(Clone, Debug)]
struct RowChoice {
    table: String,
    /// Rows that indexes named, over all reads that used them.
    named_rows: usize,
    named: bool,
    /// A read for which the indexes named too many rows, or none could.
    whole_table: bool,
}

#[derive(Debug, Default)]
struct OrderedReadObservation {
    join: Option<OrderedJoinCounts>,
    scalar_join: ScalarJoinObservation,
    proof: Option<(usize, &'static str)>,
    page: Option<OrderedPage>,
    row_choices: Vec<RowChoice>,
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
    prepared_inputs: std::sync::OnceLock<Arc<ExecutorCache>>,
    ordered_join: Option<Arc<parking_lot::Mutex<OrderedReadObservation>>>,
    /// Shared with every derivation of the statement's controls.
    work: Arc<StatementWork>,
}

impl StatementControlState {
    fn executor(&self) -> &Arc<ExecutorCache> {
        self.executor.get_or_init(Arc::default)
    }

    fn prepared_inputs(&self) -> &Arc<ExecutorCache> {
        self.prepared_inputs.get_or_init(Arc::default)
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
            prepared_inputs: Arc::clone(self.prepared_inputs()).into(),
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
            // Captured reads have independent graph and predicate state but
            // share immutable preparations and their request-wide reclaimer.
            prepared_inputs: Arc::clone(self.prepared_inputs()).into(),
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

    /// Records, for `EXPLAIN ANALYZE`, whether a filtered read of `table` reads
    /// only the `named` rows or the whole table.
    pub fn record_row_choice(&self, table: &str, named: Option<usize>) {
        let Some(slot) = &self.ordered_join else {
            return;
        };
        let choices = &mut slot.lock().row_choices;
        let at = choices.iter().position(|choice| choice.table == table);
        let at = at.unwrap_or_else(|| {
            choices.push(RowChoice {
                table: table.to_owned(),
                named_rows: 0,
                named: false,
                whole_table: false,
            });
            choices.len() - 1
        });
        let choice = &mut choices[at];
        choice.named |= named.is_some();
        choice.whole_table |= named.is_none();
        choice.named_rows = choice.named_rows.saturating_add(named.unwrap_or_default());
    }

    /// Whether every filtered read of `table` read only rows that indexes named.
    #[must_use]
    pub fn read_named_rows_only(&self, table: &str) -> bool {
        self.ordered_join.as_ref().is_some_and(|slot| {
            slot.lock()
                .row_choices
                .iter()
                .any(|choice| choice.table == table && choice.named && !choice.whole_table)
        })
    }

    /// The rows that indexes named for all reads of the statement.
    #[must_use]
    pub fn named_rows(&self) -> usize {
        self.ordered_join.as_ref().map_or(0, |slot| {
            let slot = slot.lock();
            slot.row_choices
                .iter()
                .map(|choice| choice.named_rows)
                .sum()
        })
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

    /// Records a retained join result. Any unmeasured or additional join
    /// prevents attributing one scalar strategy to the whole statement.
    pub fn record_scalar_join(&self, work: Option<ScalarJoinWork>) {
        if let Some(slot) = &self.ordered_join {
            let mut slot = slot.lock();
            slot.scalar_join = match (&slot.scalar_join, work) {
                (ScalarJoinObservation::Unobserved, Some(work)) => {
                    ScalarJoinObservation::Single(work)
                }
                _ => ScalarJoinObservation::Ambiguous,
            };
        }
    }

    #[must_use]
    pub fn scalar_join_work(&self) -> Option<ScalarJoinWork> {
        let slot = self.ordered_join.as_ref()?.lock();
        match slot.scalar_join {
            ScalarJoinObservation::Single(work) if slot.join.is_none() => Some(work),
            _ => None,
        }
    }

    pub fn with_statement_state<R>(
        &self,
        visit: impl FnOnce(&mut Option<Box<dyn std::any::Any + Send>>) -> R,
    ) -> R {
        visit(&mut self.executor().lock())
    }

    pub fn with_prepared_inputs<R>(
        &self,
        memory: &cassie_core::request::RequestMemory,
        visit: impl FnOnce(&mut Option<Box<dyn std::any::Any + Send>>) -> R,
    ) -> R {
        let inputs = self.prepared_inputs();
        let mut slot = inputs.lock();
        if slot.is_none() {
            // Retention is optional. The memory tracker must not own the
            // cache, since every retained reservation owns that tracker.
            let weak = Arc::downgrade(inputs);
            memory.install_pressure_reclaimer(move || {
                let Some(cache) = weak.upgrade() else {
                    return false;
                };
                let Some(mut entry) = cache.try_lock() else {
                    return false;
                };
                entry.take().is_some()
            });
        }
        visit(&mut slot)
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
