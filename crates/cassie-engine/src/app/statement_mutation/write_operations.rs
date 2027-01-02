//! Admitted directory views of staged writes retained through publication.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::app::{CollectionChanges, TransactionRowChange};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;
use cassie_storage::adapter::{DocumentPayload, DocumentWriteRef, StorageOverlay};

pub(super) struct WriteOperations<'a> {
    pub(super) rows: BTreeMap<String, Vec<DocumentWriteRef<'a>>>,
    _memory: QueryMemoryReservation,
}

impl<'a> WriteOperations<'a> {
    pub(super) fn from_snapshot(
        writes: impl Iterator<Item = (&'a String, &'a Arc<CollectionChanges>)>,
        controls: &QueryExecutionControls,
        transactional_ddl: Option<(&str, &StorageOverlay)>,
    ) -> Result<Self, CassieError> {
        let mut memory = controls.reserve_query_memory(0)?;
        let mut rows = BTreeMap::new();
        for (collection, changes) in writes {
            controls.check_interruption()?;
            if changes.is_empty()
                || transactional_ddl.is_some_and(|(database, overlay)| {
                    overlay.drops_collection(collection, database)
                })
            {
                continue;
            }
            let ops = borrow_operations(changes, controls, &mut memory)?;
            memory.try_grow(
                cassie_runtime::accounted::json::JSON_MAP_ENTRY_BYTES
                    .saturating_add(collection.len()),
            )?;
            rows.insert(collection.clone(), ops);
        }
        Ok(Self {
            rows,
            _memory: memory,
        })
    }
}

pub(in crate::app) fn borrow_operations<'a>(
    changes: &'a CollectionChanges,
    controls: &QueryExecutionControls,
    memory: &mut QueryMemoryReservation,
) -> Result<Vec<DocumentWriteRef<'a>>, CassieError> {
    let (mut ops, directory) =
        cassie_runtime::memory::owned::try_reserve_vec(changes.len(), memory)?;
    // Keep deletes ahead of replacements without allocating a sort buffer.
    for deletes in [true, false] {
        for (id, change) in changes.iter() {
            if matches!(change, TransactionRowChange::Delete) != deletes {
                continue;
            }
            controls.check_interruption()?;
            ops.push(match change {
                TransactionRowChange::Upsert(payload) => DocumentWriteRef::Put {
                    id,
                    payload: DocumentPayload::Packed(payload),
                },
                TransactionRowChange::Delete => DocumentWriteRef::Delete { id },
            });
        }
    }
    memory.absorb(directory);
    Ok(ops)
}
