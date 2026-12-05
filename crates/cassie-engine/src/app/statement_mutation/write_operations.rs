//! Admission for independent operation payloads held through native publication.

use std::collections::BTreeMap;
use std::mem::size_of;

use crate::app::{CassieError, CassieSession, TransactionRowChange};
use crate::midge::adapter::{DocumentWriteOp, StorageOverlay};
use crate::runtime::accounted::json::{retained_bytes, JSON_MAP_ENTRY_BYTES};
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};

pub(super) struct WriteOperations {
    pub(super) rows: BTreeMap<String, Vec<DocumentWriteOp>>,
    _memory: QueryMemoryReservation,
}

impl WriteOperations {
    pub(super) fn from_session(
        session: &CassieSession,
        controls: &QueryExecutionControls,
        transactional_ddl: Option<(&str, &StorageOverlay)>,
    ) -> Result<Self, CassieError> {
        let mut memory = controls.reserve_query_memory(0)?;
        let mut rows = BTreeMap::new();
        for (collection, changes) in session.transaction_write_snapshot().iter() {
            controls.check_interruption()?;
            if changes.is_empty()
                || transactional_ddl.is_some_and(|(database, overlay)| {
                    overlay.drops_collection(collection, database)
                })
            {
                continue;
            }
            let ops = clone_operations(changes, controls, &mut memory)?;
            memory.try_grow(JSON_MAP_ENTRY_BYTES.saturating_add(collection.len()))?;
            rows.insert(collection.clone(), ops);
        }
        Ok(Self {
            rows,
            _memory: memory,
        })
    }
}

pub(in crate::app) fn clone_operations(
    changes: &BTreeMap<String, TransactionRowChange>,
    controls: &QueryExecutionControls,
    memory: &mut QueryMemoryReservation,
) -> Result<Vec<DocumentWriteOp>, CassieError> {
    let mut batch_bytes = 0usize;
    for (id, change) in changes {
        controls.check_interruption()?;
        let payload_bytes = match change {
            TransactionRowChange::Upsert(payload) => retained_bytes(payload)?,
            TransactionRowChange::Delete => 0,
        };
        batch_bytes = batch_bytes
            .checked_add(size_of::<DocumentWriteOp>())
            .and_then(|bytes| bytes.checked_add(id.len()))
            .and_then(|bytes| bytes.checked_add(payload_bytes))
            .ok_or_else(overflow)?;
    }
    // The storage adapter retains separate canonical, sorted and prepared
    // operation payloads alongside the caller's batch while applying retries.
    memory.try_grow(batch_bytes.checked_mul(4).ok_or_else(overflow)?)?;
    let (mut ops, directory) =
        crate::runtime::owned_memory::try_reserve_vec(changes.len(), memory)?;
    // Keep deletes ahead of replacements without allocating a sort buffer.
    for deletes in [true, false] {
        for (id, change) in changes {
            if matches!(change, TransactionRowChange::Delete) != deletes {
                continue;
            }
            controls.check_interruption()?;
            let id = id.clone();
            ops.push(match change {
                TransactionRowChange::Upsert(payload) => DocumentWriteOp::Put {
                    id,
                    payload: payload.clone(),
                },
                TransactionRowChange::Delete => DocumentWriteOp::Delete { id },
            });
        }
    }
    memory.absorb(directory);
    Ok(ops)
}

fn overflow() -> CassieError {
    CassieError::ResourceLimit("transaction publication accounting overflow".to_owned())
}
