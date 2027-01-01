//! `TRUNCATE`: empties every listed table in one statement mutation batch.
//!
//! Rows are removed through the statement's staging session, so a surrounding
//! transaction keeps the truncation private until COMMIT and a ROLLBACK
//! restores the rows. `RESTART IDENTITY` resets the owned sequences; inside a
//! transaction the restart is staged with the rows and publishes at COMMIT.

use std::collections::BTreeSet;

use super::{check_timeout, Cassie, CassieSession, QueryError};
use crate::executor::execution::sequence_default_dependents::same_relation;
use crate::executor::execution::{command_output, materialized_projection};
use crate::sql::ast::TruncateStatement;
use cassie_mutations::write::truncate::expand_truncated_tables;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::DiagnosticError;
use cassie_runtime::QueryResult;

pub(in crate::executor::execution) fn execute_truncate(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &TruncateStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    check_timeout(controls)?;
    let tables = truncated_tables(cassie, statement)?;
    for table in &tables {
        materialized_projection::reject_write(cassie, table)?;
    }
    let gated = || {
        let collections = tables
            .iter()
            .flat_map(|table| cassie.referential_write_collections(table))
            .collect::<BTreeSet<_>>();
        collections.into_iter().collect::<Vec<_>>()
    };
    let output = command_output::empty("TRUNCATE TABLE", controls)?;
    cassie.with_statement_write_gates(gated, controls, || {
        let batch = cassie
            .new_statement_batch(session)
            .map_err(QueryError::from)?;
        for table in &tables {
            delete_every_row(cassie, batch.session(), table, controls)?;
        }
        check_timeout(controls)?;
        if statement.restart_identity {
            let working_cassie = cassie.with_statement_metadata_writer(batch.session())?;
            restart_owned_sequences(&working_cassie, session, batch.session(), &tables)?;
        }
        cassie
            .publish_statement_batch(session, batch, controls)
            .map_err(QueryError::from)?;
        if !session.is_some_and(CassieSession::is_transaction_active) {
            for table in &tables {
                cassie.refresh_committed_truncate_projection_metadata(table);
            }
        }
        Ok::<_, QueryError>(())
    })?;
    // COMMIT marks what is derived from a table that a transaction truncated.
    if !session.is_some_and(CassieSession::is_transaction_active) {
        for table in &tables {
            crate::executor::mark_truncated_source_stale(cassie, table)?;
        }
    }
    Ok(output)
}

/// The listed tables plus, under `CASCADE`, every table that references one.
fn truncated_tables(
    cassie: &Cassie,
    statement: &TruncateStatement,
) -> Result<Vec<String>, QueryError> {
    expand_truncated_tables(
        &statement.tables,
        statement.cascade,
        |table| canonical_name(cassie, table),
        |table| referencing_tables(cassie, table),
    )
    .map_err(|unlisted| {
        let child = crate::catalog::local_name(&unlisted.referencing);
        QueryError::Cassie(
            DiagnosticError::new(
                "0A000",
                "cannot truncate a table referenced in a foreign key constraint",
            )
            .with_detail(format!(
                "Table \"{child}\" references \"{}\".",
                crate::catalog::local_name(&unlisted.referenced)
            ))
            .with_hint(format!(
                "Truncate table \"{child}\" at the same time, or use TRUNCATE ... CASCADE."
            ))
            .into(),
        )
    })
}

fn canonical_name(cassie: &Cassie, table: &str) -> String {
    cassie
        .catalog
        .get_schema(table)
        .map_or_else(|| table.to_string(), |schema| schema.collection)
}

/// Tables whose foreign keys reference `table`, excluding `table` itself.
fn referencing_tables(cassie: &Cassie, table: &str) -> Vec<String> {
    let mut out = Vec::new();
    for collection in cassie.catalog.list_collections_canonical() {
        if collection.name.eq_ignore_ascii_case(table) {
            continue;
        }
        let references =
            cassie
                .catalog
                .get_constraints(&collection.name)
                .iter()
                .any(|constraint| {
                    constraint
                        .references_table
                        .as_deref()
                        .is_some_and(|referenced| {
                            canonical_name(cassie, referenced).eq_ignore_ascii_case(table)
                        })
                });
        if references {
            out.push(collection.name.clone());
        }
    }
    out
}

fn delete_every_row(
    cassie: &Cassie,
    working: &CassieSession,
    table: &str,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    check_timeout(controls)?;
    let ranges = cassie
        .midge
        .collection_truncate_ranges(table)
        .map_err(QueryError::from)?;
    working.discard_staged_writes_for_relation(table)?;
    let collection = cassie.midge.canonical_collection_name(table);
    let storage_id = cassie.catalog.collection_storage_id(table);
    let overlay = working
        .transaction_storage_overlay()
        .map_err(QueryError::from)?;
    let committed = {
        let _fresh = crate::app::StatementReadScope::enter(None);
        // The checkpoint of the replayed events goes with the rows (#2030).
        cassie
            .midge
            .stage_replay_state_reset(&overlay, &collection)
            .map_err(QueryError::from)?;
        let database = working
            .current_database()
            .unwrap_or(&cassie.default_database);
        committed_generation(cassie, database, storage_id)?
    };
    let mut overlay = overlay.lock();
    overlay.stage_truncate(ranges);
    if let Some((published, generation)) = committed {
        overlay.record_truncate_generation(&published, generation);
    }
    if let Some(storage_id) = storage_id {
        overlay.record_truncated_relation(storage_id);
    }
    Ok(())
}

/// The latest committed write generation is a truncate's linearization point:
/// rows committed before it are visible and deleted, and COMMIT rejects a
/// pending truncate once a later write advanced it (#1921).
///
/// Other sessions write to the published table, which this transaction may have
/// renamed or altered, so the generation is read under the published name
/// (#2333). A table that the transaction created has no other writer.
pub(in crate::executor::execution) fn committed_generation(
    cassie: &Cassie,
    database: &str,
    storage_id: Option<u64>,
) -> Result<Option<(String, u64)>, QueryError> {
    let Some(published) = storage_id.and_then(|id| {
        cassie
            .publication_catalog
            .collection_name_by_storage_id_in_database(id, database, &cassie.default_database)
    }) else {
        return Ok(None);
    };
    let published = cassie.midge.canonical_collection_name(&published);
    let generation = cassie
        .midge
        .committed_collection_generation(&published)
        .map_err(QueryError::from)?;
    Ok(Some((published, generation)))
}

/// Sequences owned by a column of one of `tables`, including identity sequences.
fn owned_sequences(cassie: &Cassie, tables: &[String]) -> Vec<String> {
    let mut sequences = BTreeSet::new();
    for table in tables {
        for constraint in cassie.catalog.get_constraints(table) {
            if constraint.identity.is_some() {
                if let Some(sequence) = constraint.default_sequence {
                    sequences.insert(sequence);
                }
            }
        }
    }
    for sequence in cassie.catalog.list_sequences() {
        if sequence.owned_by.as_ref().is_some_and(|owner| {
            tables
                .iter()
                .any(|table| same_relation(cassie, &owner.table, table))
        }) {
            sequences.insert(sequence.name);
        }
    }
    sequences.into_iter().collect()
}

fn restart_owned_sequences(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    working: &CassieSession,
    tables: &[String],
) -> Result<(), QueryError> {
    // Inside a transaction the restart is staged in the transaction's storage
    // overlay and publishes in the same atomic Data commit as the truncation.
    // Savepoint rollback restores it and ROLLBACK discards it, so there is no
    // separately committed restart to compensate for (#1302).
    let transactional = session.is_some_and(CassieSession::is_transaction_active);
    for sequence in owned_sequences(cassie, tables) {
        let private = cassie
            .catalog
            .get_sequence(&sequence)
            .map(|metadata| cassie.midge.is_private_sequence(&metadata))
            .transpose()
            .map_err(QueryError::from)?
            .unwrap_or(false);
        let staged = private || transactional;
        let _staging_scope = if staged {
            Some(
                cassie
                    .midge
                    .enter_transactional_ddl_scope(
                        working
                            .current_database()
                            .unwrap_or(&cassie.default_database),
                        working.transaction_storage_overlay()?,
                        true,
                    )
                    .map_err(QueryError::from)?,
            )
        } else {
            None
        };
        #[cfg(test)]
        if staged {
            restart_pause::after_overlay_capture();
        }
        let ((), updated) = cassie
            .midge
            .update_sequence(&sequence, |metadata| {
                let mut cursor = metadata.cursor();
                cursor.restart(&metadata.parameters(), None)?;
                metadata.set_cursor(cursor);
                Ok(())
            })
            .map_err(QueryError::from)?;
        if transactional && !private {
            working
                .transaction_storage_overlay()?
                .lock()
                .stage_sequence_cursor(updated.object_id);
        }
        // A staged restart must not reach the published catalog before COMMIT.
        if !staged || working.transaction_catalog_overlay().is_some() {
            cassie.metadata_write_catalog.register_sequence(updated);
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "dml_truncate_hash_tests.rs"]
mod hash_tests;

#[cfg(test)]
#[path = "dml_truncate_restart_tests.rs"]
mod restart_tests;

#[cfg(test)]
impl Cassie {
    pub(crate) fn pause_truncate_restart_after_overlay_capture_for_test(
        entered: std::sync::mpsc::SyncSender<()>,
        resume: std::sync::mpsc::Receiver<()>,
    ) -> restart_pause::Guard {
        restart_pause::install(entered, resume)
    }
}

#[cfg(test)]
mod restart_pause {
    use std::cell::RefCell;
    use std::sync::mpsc::{Receiver, SyncSender};
    use std::time::Duration;

    thread_local! {
        static NEXT: RefCell<Option<(SyncSender<()>, Receiver<()>)>> = const { RefCell::new(None) };
    }

    pub(crate) struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            NEXT.with(|slot| {
                slot.borrow_mut().take();
            });
        }
    }

    pub(super) fn install(entered: SyncSender<()>, resume: Receiver<()>) -> Guard {
        NEXT.with(|slot| assert!(slot.replace(Some((entered, resume))).is_none()));
        Guard
    }

    pub(super) fn after_overlay_capture() {
        if let Some((entered, resume)) = NEXT.with(|slot| slot.borrow_mut().take()) {
            entered.send(()).expect("restart overlay captured");
            resume
                .recv_timeout(Duration::from_secs(10))
                .expect("resume restart");
        }
    }
}
