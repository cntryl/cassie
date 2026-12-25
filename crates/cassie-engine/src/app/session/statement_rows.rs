//! The rows that the data-changing queries of one statement change.
//!
//! PostgreSQL changes a row once in a statement: a query that meets a row which
//! an earlier query of its statement has changed leaves it alone. Rows that
//! only a referential action changed do not count, because those actions run
//! after the statement.

use std::collections::HashMap;
use std::mem::size_of;

use super::{Arc, CassieSession, Mutex};
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::memory::retained::add;
use cassie_runtime::CassieError;

#[derive(Debug)]
struct ChangedRows {
    /// The query that changed each row, by table and row.
    queries: HashMap<String, HashMap<String, usize>>,
    memory: QueryMemoryReservation,
}

/// The changed rows as one query of the statement sees them.
#[derive(Debug, Clone)]
pub(super) struct StatementRows {
    changed: Arc<Mutex<ChangedRows>>,
    /// The number of the query in the order in which they run.
    query: usize,
    /// Whether the later queries leave the rows of this one alone.
    keeps_rows: bool,
}

impl StatementRows {
    /// These rows for another attempt at the same query: what the previous
    /// attempt changed was discarded with it.
    pub(super) fn for_attempt(&self) -> Self {
        if self.keeps_rows {
            for rows in self.changed.lock().queries.values_mut() {
                rows.retain(|_, query| *query != self.query);
            }
        }
        self.clone()
    }
}

impl CassieSession {
    /// Makes the queries of a statement remember the rows they change.
    pub(crate) fn track_statement_rows(
        &mut self,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        self.statement_rows = Some(StatementRows {
            changed: Arc::new(Mutex::new(ChangedRows {
                queries: HashMap::new(),
                memory: controls.reserve_query_memory(0)?,
            })),
            query: 0,
            keeps_rows: false,
        });
        Ok(())
    }

    pub(crate) const fn tracks_statement_rows(&self) -> bool {
        self.statement_rows.is_some()
    }

    /// The session in which query `query` of the statement runs. `keeps_rows`
    /// says whether the later queries leave alone the rows it changes.
    pub(crate) fn for_statement_query(&self, query: usize, keeps_rows: bool) -> Self {
        let mut session = self.clone();
        if let Some(rows) = &mut session.statement_rows {
            rows.query = query;
            rows.keeps_rows = keeps_rows;
        }
        session
    }

    /// Whether the running query may change row `id` of `table`, which then
    /// is its own: `false` when an earlier query of the statement changed it.
    pub(crate) fn claim_statement_row(&self, table: &str, id: &str) -> Result<bool, CassieError> {
        let Some(rows) = &self.statement_rows else {
            return Ok(true);
        };
        let mut changed = rows.changed.lock();
        let known = changed.queries.get(table).and_then(|ids| ids.get(id));
        if let Some(query) = known {
            return Ok(*query == rows.query);
        }
        if rows.keeps_rows {
            let bytes = add(size_of::<(String, usize)>(), id.len())?;
            changed.memory.try_grow(bytes)?;
            changed
                .queries
                .entry(table.to_owned())
                .or_default()
                .insert(id.to_owned(), rows.query);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CassieRuntimeLimits;
    use cassie_runtime::memory::retained::hash_table_bytes;
    use std::time::Instant;

    fn controls(bytes: usize) -> QueryExecutionControls {
        QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: bytes,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        )
    }

    #[test]
    fn should_reserve_both_claim_maps_before_retaining_the_first_row() {
        // Arrange
        let required = hash_table_bytes::<(String, HashMap<String, usize>)>(1).unwrap()
            + hash_table_bytes::<(String, usize)>(1).unwrap()
            + "items".len()
            + "1".len();

        // Act
        let claims = [required - 1, required].map(|budget| {
            let controls = controls(budget);
            let mut session = CassieSession::new("root".into(), None);
            session.track_statement_rows(&controls).unwrap();
            let writer = session.for_statement_query(0, true);
            let result = writer.claim_statement_row("items", "1");
            (result, controls.current_query_memory_bytes())
        });

        // Assert
        assert!(matches!(claims[0], (Err(CassieError::ResourceLimit(_)), 0)));
        assert!(matches!(claims[1], (Ok(true), bytes) if bytes == required));
    }

    #[test]
    fn should_reuse_row_claims_on_retry_and_preserve_the_previous_writer() {
        // Arrange
        let controls = controls(4096);
        let mut session = CassieSession::new("root".into(), None);
        session.track_statement_rows(&controls).unwrap();
        let earlier = session.for_statement_query(0, true);
        let writer = session.for_statement_query(1, true);
        assert!(earlier.claim_statement_row("a", "1").unwrap());
        assert!(writer.claim_statement_row("b", "1").unwrap());
        let first_charge = controls.current_query_memory_bytes();

        // Act
        let retry = writer.statement_rows.as_ref().unwrap().for_attempt();
        let blocked = writer.claim_statement_row("a", "1").unwrap();
        let claimed = writer.claim_statement_row("b", "1").unwrap();

        // Assert
        assert!(!blocked);
        assert!(claimed);
        assert_eq!(controls.current_query_memory_bytes(), first_charge);
        drop(retry);
    }
}
