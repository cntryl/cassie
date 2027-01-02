//! The write gates of one statement (#2032).
//!
//! The referential gate exists once for the server. A statement needs it when it
//! can take the gate of a second table while it holds the first: for a foreign
//! key, for the output of a rollup, and for the statements inside a CALL or a
//! data-changing WITH. All others hold the gate of their own table only, and
//! never wait for another one meanwhile, so they cannot be part of a deadlock.

use crate::midge::adapter::PublicationControlScope;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_storage::adapter::QueryStorageRequest;
use std::cell::RefCell;
use std::sync::Arc;

use super::{statement_mutation::DeferredRollupRefresh, Cassie};

thread_local! {
    static HELD: RefCell<Vec<HeldGates>> = const { RefCell::new(Vec::new()) };
}

/// Proof local to the synchronous operation inside the outer write gates.
/// The complete set includes the referential gate when the statement needs it.
struct HeldGates {
    midge: Arc<cassie_storage::adapter::Midge>,
    catalog: crate::catalog::Catalog,
    revision: u64,
    collections: Vec<String>,
    needs_embeddings: bool,
    deferred_rollups: Vec<DeferredRollupRefresh>,
}

struct RestoreGates<'a>(&'a mut Vec<DeferredRollupRefresh>);

impl Drop for RestoreGates<'_> {
    fn drop(&mut self) {
        HELD.with(|held| {
            let mut held = held.borrow_mut();
            let mut finished = held.pop().expect("installed statement gates");
            if finished.deferred_rollups.is_empty() {
                return;
            }
            if let Some(parent) = held
                .iter_mut()
                .rev()
                .find(|owner| Arc::ptr_eq(&owner.midge, &finished.midge))
            {
                parent
                    .deferred_rollups
                    .append(&mut finished.deferred_rollups);
            } else {
                self.0.append(&mut finished.deferred_rollups);
            }
        });
    }
}

impl Cassie {
    fn enter_statement_gates<'a>(
        &self,
        gates: &StatementGates,
        deferred: &'a mut Vec<DeferredRollupRefresh>,
    ) -> RestoreGates<'a> {
        let held = HeldGates {
            midge: Arc::clone(&self.midge),
            catalog: self.catalog.clone(),
            revision: gates.revision,
            collections: gates.collections.clone(),
            needs_embeddings: gates.collections.iter().any(|table| {
                self.catalog
                    .list_vector_indexes(table)
                    .iter()
                    .any(|index| index.source_field != index.field)
            }),
            deferred_rollups: Vec::new(),
        };
        HELD.with(|current| current.borrow_mut().push(held));
        RestoreGates(deferred)
    }

    /// Reuse the statement's conclusions only under the same catalog, storage
    /// owner, binding revision, and exact table name. Other paths reacquire.
    pub(super) fn held_write_gates(&self, collection: &str) -> Option<bool> {
        HELD.with(|current| {
            let current = current.borrow();
            let held = current.last()?;
            (Arc::ptr_eq(&self.midge, &held.midge)
                && self.catalog.shares_state_with(&held.catalog)
                && self.catalog.binding_revision() == held.revision
                && held.collections.iter().any(|table| table == collection))
            .then_some(held.needs_embeddings)
        })
    }

    /// Retains acknowledged rollup work until the outermost gate for this store releases.
    /// A caller outside a statement gate can run the receipt immediately.
    pub(super) fn defer_rollup_refresh(
        &self,
        refresh: DeferredRollupRefresh,
    ) -> Option<DeferredRollupRefresh> {
        HELD.with(|held| {
            if let Some(owner) = held
                .borrow_mut()
                .iter_mut()
                .rev()
                .find(|owner| Arc::ptr_eq(&owner.midge, &self.midge))
            {
                owner.deferred_rollups.push(refresh);
                None
            } else {
                Some(refresh)
            }
        })
    }

    /// Runs `operation` with the gates of `tables`, which returns the written
    /// table and those that foreign keys connect with it. The wait for a gate
    /// ends when the statement is canceled or times out.
    pub(crate) fn with_statement_write_gates<T, E: From<cassie_storage::adapter::StorageError>>(
        &self,
        tables: impl Fn() -> Vec<String>,
        controls: &QueryExecutionControls,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let mut operation = Some(operation);
        loop {
            let gates = self.statement_gates(&tables);
            let mut deferred = Vec::new();
            let done = self.midge.with_transaction_write_gates(
                &gates.collections,
                gates.referential,
                &controls.storage_request(),
                || {
                    self.run_if_current(&gates, &tables, &mut operation, &mut deferred)
                        .transpose()
                },
            );
            for refresh in deferred {
                refresh.finish();
            }
            if let Some(done) = done? {
                return Ok(done);
            }
        }
    }

    /// Like [`Self::with_statement_write_gates`] for a write of single rows. The
    /// wait for the gates ends with the request that encloses this call.
    pub(crate) fn with_row_write_gates<T>(
        &self,
        collection: &str,
        operation: impl FnOnce() -> Result<T, CassieError>,
    ) -> Result<T, CassieError> {
        if self.held_write_gates(collection).is_some() {
            return operation();
        }
        let tables = || self.referential_write_collections(collection);
        let mut operation = Some(operation);
        loop {
            let gates = self.statement_gates(tables);
            let mut deferred = Vec::new();
            let check = PublicationControlScope::check_current;
            let run = || {
                self.run_if_current(&gates, tables, &mut operation, &mut deferred)
                    .transpose()
            };
            let done = if gates.referential {
                self.midge
                    .with_collection_write_gates_interruptible(&gates.collections, check, run)
            } else {
                self.midge
                    .with_collection_gates_interruptible(&gates.collections, check, run)
            };
            for refresh in deferred {
                refresh.finish();
            }
            if let Some(done) = done? {
                return Ok(done);
            }
        }
    }

    fn statement_gates(&self, tables: impl Fn() -> Vec<String>) -> StatementGates {
        let version = self.catalog.version();
        let revision = self.catalog.binding_revision();
        let collections = tables();
        let referential = match collections.as_slice() {
            [table] => {
                self.has_enclosing_row_statement()
                    || !self.catalog.list_rollups_for_source(table).is_empty()
            }
            _ => true,
        };
        StatementGates {
            version,
            revision,
            collections,
            referential,
        }
    }

    /// Runs `operation` unless a schema change connected the table with another
    /// one while this thread waited for `gates`.
    fn run_if_current<T>(
        &self,
        gates: &StatementGates,
        tables: impl Fn() -> Vec<String>,
        operation: &mut Option<impl FnOnce() -> T>,
        deferred: &mut Vec<DeferredRollupRefresh>,
    ) -> Option<T> {
        if self.catalog.version() != gates.version {
            let current = self.statement_gates(tables);
            if current.collections != gates.collections || current.referential != gates.referential
            {
                return None;
            }
        }
        let _held = self.enter_statement_gates(gates, deferred);
        operation.take().map(|operation| operation())
    }
}

struct StatementGates {
    version: u64,
    revision: u64,
    collections: Vec<String>,
    referential: bool,
}

#[cfg(test)]
mod constraint_reads;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CassieRuntimeLimits;
    use std::sync::mpsc;
    use std::time::Instant;

    /// Refs #2052.
    #[test]
    fn should_finish_an_acknowledged_rollup_after_nested_gates_return_an_error() {
        // Arrange
        let cassie =
            Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
                .expect("cassie");
        cassie.startup().expect("startup");
        let session = cassie.create_session("root", None);
        for sql in [
            "CREATE TABLE nested_rollup_source (tenant TEXT, event_at TIMESTAMP)",
            "CREATE TABLE nested_rollup_neighbor (id INT)",
            "CREATE ROLLUP nested_rollup ON nested_rollup_source \
             USING time_bucket('1 hour', event_at) GROUP BY tenant AGGREGATES COUNT(*) AS total",
        ] {
            cassie.execute_sql(&session, sql, vec![]).expect(sql);
        }
        let source = cassie
            .midge
            .canonical_collection_name("nested_rollup_source");
        let neighbor = cassie
            .midge
            .canonical_collection_name("nested_rollup_neighbor");
        let rollup = || cassie.catalog.get_rollup("nested_rollup").unwrap();
        let before = rollup().refresh_cursor.source_generation;
        let controls = cassie.runtime.query_controls(Instant::now());

        // Act
        let result = cassie.with_statement_write_gates(
            || vec![source.clone()],
            &controls,
            || -> Result<(), CassieError> {
                cassie.with_row_write_gates(&neighbor, || {
                    cassie
                        .execute_sql(
                            &session,
                            "INSERT INTO nested_rollup_source VALUES ('a', '2026-01-01T00:10:00Z')",
                            vec![],
                        )
                        .unwrap();
                    assert_eq!(rollup().refresh_cursor.source_generation, before);
                    Ok(())
                })?;
                assert_eq!(rollup().refresh_cursor.source_generation, before);
                Err(CassieError::Execution("outer work stopped".into()))
            },
        );
        let committed = cassie.midge.collection_generation(&source).unwrap();

        // Assert
        assert!(result.is_err());
        assert_eq!(committed, before + 1);
        assert!(rollup().is_fresh(committed));
        assert!(!cassie.midge.has_rollup_maintenance_debt(&source).unwrap());
    }

    /// Refs #2032.
    #[test]
    fn should_choose_the_gates_again_after_a_foreign_key_was_added_meanwhile() {
        // Arrange
        let cassie =
            Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
                .expect("cassie");
        let session = cassie.create_session("root", None);
        for sql in [
            "CREATE TABLE parent (id INT PRIMARY KEY)",
            "CREATE TABLE child (id INT PRIMARY KEY, parent_id INT)",
        ] {
            cassie.execute_sql(&session, sql, vec![]).expect(sql);
        }
        let child = cassie.referential_write_collections("child");
        let (chosen, was_chosen) = mpsc::sync_channel(1);

        // Act
        let gated = std::thread::scope(|scope| {
            let writer = cassie.midge.with_collection_gates(&child, || {
                let (writer_cassie, first) = (&cassie, &child[0]);
                let writer = scope.spawn(move || {
                    let controls = QueryExecutionControls::from_limits(
                        &CassieRuntimeLimits::default(),
                        Instant::now(),
                    );
                    let tables = || {
                        let tables = writer_cassie.referential_write_collections(first);
                        let _ = chosen.try_send(());
                        tables
                    };
                    writer_cassie.with_statement_write_gates(tables, &controls, || {
                        let parent = writer_cassie.midge.collection_write_gate("parent");
                        Ok::<_, CassieError>(parent.is_owned_by_current_thread())
                    })
                });
                was_chosen.recv().expect("the writer chose its gates");
                cassie
                    .execute_sql(
                        &session,
                        "ALTER TABLE child ADD FOREIGN KEY (parent_id) REFERENCES parent (id)",
                        vec![],
                    )
                    .expect("add the foreign key");
                writer
            });
            writer.join().expect("writer thread")
        });

        // Assert
        assert!(gated.expect("write"));
    }
}
