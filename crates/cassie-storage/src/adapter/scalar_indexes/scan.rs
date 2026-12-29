use cntryl_midge::Query;
use std::ops::ControlFlow;

use crate::adapter::StorageRequestContext;
use crate::catalog::IndexMeta;
use cassie_core::request::accounted::AccountedVec;

use super::codec::{
    covering_fields_retained_bytes, decode_covering_fields, integer_covering_fields,
};
use super::probe_cache::{self, ProbeKey};
use super::staged::StagedIndexRows;
use super::{CassieError, Midge, ScalarIndexScanHit, ScalarIndexScanRequest};
use crate::adapter::key_encoding;

#[cfg(test)]
#[path = "scan_tests.rs"]
mod tests;

/// A scalar index resolved once for one statement snapshot.
pub struct PreparedScalarIndexScan {
    database: String,
    index: IndexMeta,
}

/// Charges one index hit, validates its covering fields and passes its row ID on.
fn id_hit<E: From<CassieError>>(
    controls: &StorageRequestContext<'_>,
    index: &IndexMeta,
    key: &[u8],
    raw_value: &[u8],
    visit: &mut impl FnMut(&str) -> Result<bool, E>,
) -> Result<bool, E> {
    let _memory =
        controls.reserve_query_memory(scalar_index_hit_variable_bytes(key, raw_value)?)?;
    let id = decode_scalar_index_id_ref(index, key)?;
    if !raw_value.is_empty() && !integer_covering_fields(raw_value) {
        decode_covering_fields(raw_value)?;
    }
    visit(id)
}

impl Midge {
    ///
    /// # Errors
    /// Returns index read, range validation, or request-control errors.
    pub fn scan_scalar_index_controlled(
        &self,
        index: &IndexMeta,
        request: &ScalarIndexScanRequest,
        controls: &StorageRequestContext<'_>,
    ) -> Result<AccountedVec<ScalarIndexScanHit>, CassieError> {
        self.scan_scalar_index_with_staged(index, request, None, controls)
    }

    /// As [`Self::scan_scalar_index_controlled`], with the rows a transaction
    /// has staged in place of the stored versions of them.
    ///
    /// # Errors
    /// Returns index read, range validation, or request-control errors.
    pub fn scan_scalar_index_with_staged(
        &self,
        index: &IndexMeta,
        request: &ScalarIndexScanRequest,
        staged: Option<&dyn StagedIndexRows>,
        controls: &StorageRequestContext<'_>,
    ) -> Result<AccountedVec<ScalarIndexScanHit>, CassieError> {
        let mut hits = AccountedVec::try_new(controls.memory())?;
        self.visit_scalar_entries(index, request, staged, controls, |index, key, raw_value| {
            hits.try_push_with_result(scalar_index_hit_variable_bytes(key, raw_value)?, || {
                decode_scalar_index_hit(index, key, raw_value)
            })?;
            Ok::<_, CassieError>(true)
        })?;
        Ok(hits)
    }

    /// Keep one native cursor open while downstream joins accept or reject each entry.
    ///
    /// # Errors
    /// Returns index read, request-control, or visitor errors.
    pub fn visit_scalar_index_documents<E: From<CassieError>>(
        &self,
        index: &IndexMeta,
        request: &ScalarIndexScanRequest,
        controls: &StorageRequestContext<'_>,
        visit: impl FnMut(crate::adapter::DocumentRef) -> Result<bool, E>,
    ) -> Result<(), E> {
        self.visit_scalar_index_documents_with_staged(index, request, None, controls, visit)
    }

    /// As [`Self::visit_scalar_index_documents`], with the rows a transaction
    /// has staged in place of the stored versions of them.
    ///
    /// # Errors
    /// Returns index read, request-control, or visitor errors.
    pub fn visit_scalar_index_documents_with_staged<E: From<CassieError>>(
        &self,
        index: &IndexMeta,
        request: &ScalarIndexScanRequest,
        staged: Option<&dyn StagedIndexRows>,
        controls: &StorageRequestContext<'_>,
        mut visit: impl FnMut(crate::adapter::DocumentRef) -> Result<bool, E>,
    ) -> Result<(), E> {
        self.visit_scalar_entries(index, request, staged, controls, |index, key, raw_value| {
            let _memory =
                controls.reserve_query_memory(scalar_index_hit_variable_bytes(key, raw_value)?)?;
            let hit = decode_scalar_index_hit(index, key, raw_value)?;
            visit(crate::adapter::DocumentRef {
                id: hit.id,
                payload: serde_json::Value::Object(hit.fields),
            })
        })
    }

    /// Visit only row IDs, keeping the ordinary hit charge and validation order.
    ///
    /// # Errors
    /// Returns index read, request-control, decoding, or visitor errors.
    #[doc(hidden)]
    pub fn visit_scalar_index_ids<E: From<CassieError>>(
        &self,
        index: &IndexMeta,
        request: &ScalarIndexScanRequest,
        controls: &StorageRequestContext<'_>,
        mut visit: impl FnMut(String) -> Result<bool, E>,
    ) -> Result<(), E> {
        self.visit_scalar_entries(index, request, None, controls, |index, key, raw_value| {
            id_hit(controls, index, key, raw_value, &mut |id| {
                visit(id.to_owned())
            })
        })
    }

    /// Whether the scan names fewer than `limit` index entries. It reads at most
    /// `limit` entries and decodes none of them, so it costs only the traversal.
    ///
    /// # Errors
    /// Returns index read, range validation, or request-control errors.
    pub fn scalar_index_entries_below(
        &self,
        index: &IndexMeta,
        request: &ScalarIndexScanRequest,
        controls: &StorageRequestContext<'_>,
        limit: u64,
    ) -> Result<bool, CassieError> {
        let (tx, index) = self.resolve_scalar_read(index, controls)?;
        if request.limit == Some(0) {
            return Ok(limit > 0);
        }
        let mut probe = Self::probe_key(&tx, &index, request)?;
        let proof =
            if limit > 0 && !controls.has_scan_control() && tx.checkpoint_storage().is_none() {
                tx.heap_snapshot()
            } else {
                None
            };
        if let (Some((epochs, epoch)), Some(key)) = (proof, &mut probe) {
            check_controls(controls)?;
            key.use_count(true);
            let recorded = self
                .index_probe_cache
                .lookup(epochs, key.relation, &key.key, epoch);
            if let Some(answer) =
                recorded.and_then(|bytes| probe_cache::count_answer(&bytes, limit))
            {
                check_controls(controls)?;
                return Ok(answer);
            }
            key.use_count(false);
        }

        let mut entries = 0_u64;
        self.scan_probe(&tx, &index, request, controls, probe.as_ref(), |_, _, _| {
            entries += 1;
            Ok::<_, CassieError>(entries < limit)
        })?;
        if let (Some((epochs, epoch)), Some(mut key), Some(bytes)) =
            (proof, probe, probe_cache::count_proof(entries, limit))
        {
            key.use_count(true);
            self.index_probe_cache
                .fill(epochs, key.relation, &key.key, epoch, &bytes);
        }
        Ok(entries < limit)
    }

    /// Resolves `index` once for repeated [`Self::visit_prepared_scalar_index_ids`]
    /// calls that read one statement snapshot, so each visit skips the name,
    /// catalog and row-schema lookups.
    ///
    /// # Errors
    /// Returns catalog, schema or unsupported-index errors.
    #[doc(hidden)]
    pub fn prepare_scalar_index_scan(
        &self,
        index: &IndexMeta,
    ) -> Result<PreparedScalarIndexScan, CassieError> {
        let collection = self.canonical_collection_name(&index.collection);
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        let index = self.resolve_scalar_scan_index(index, &collection, &tx)?;
        let database = crate::catalog::relation_database_name(&collection)
            .unwrap_or_else(|| self.default_database.clone());
        Ok(PreparedScalarIndexScan { database, index })
    }

    /// [`Self::visit_scalar_index_ids`] over an index resolved by
    /// [`Self::prepare_scalar_index_scan`] for the same statement snapshot.
    ///
    /// # Errors
    /// Returns index read, request-control, decoding, or visitor errors.
    #[doc(hidden)]
    pub fn visit_prepared_scalar_index_ids<E: From<CassieError>>(
        &self,
        prepared: &PreparedScalarIndexScan,
        request: &ScalarIndexScanRequest,
        controls: &StorageRequestContext<'_>,
        visit: impl FnMut(String) -> Result<bool, E>,
    ) -> Result<(), E> {
        self.visit_prepared_scalar_index_ids_with_staged(prepared, request, None, controls, visit)
    }

    /// The prepared, unstaged path for one integer equality component. The
    /// callback borrows the current entry's ID only while its lease is held.
    ///
    /// # Errors
    /// Returns the same read, request-control, decode and visitor errors as
    /// [`Self::visit_prepared_scalar_index_ids`].
    #[doc(hidden)]
    pub fn visit_prepared_scalar_integer_ids<E: From<CassieError>>(
        &self,
        prepared: &PreparedScalarIndexScan,
        value: i64,
        controls: &StorageRequestContext<'_>,
        mut visit: impl FnMut(&str) -> Result<bool, E>,
    ) -> Result<(), E> {
        check_controls(controls)?;
        let tx = self.begin_database_readonly_tx(&prepared.database)?;
        let index = &prepared.index;
        let request = || ScalarIndexScanRequest {
            equality_prefix: vec![value.into()],
            ..ScalarIndexScanRequest::default()
        };
        let visitor = |index: &IndexMeta, key: &[u8], raw_value: &[u8]| {
            id_hit(controls, index, key, raw_value, &mut visit)
        };
        if tx.heap_snapshot().is_none() || tx.checkpoint_storage().is_some() {
            return self.scan_resolved_entries(&tx, index, &request(), controls, visitor);
        }
        let (relation, id) = Self::scalar_index_storage_ids(index)?;
        let key = probe_cache::integer_key(relation, id, value);
        self.scan_with_key(
            &tx,
            index,
            controls,
            Some((relation, &key)),
            || Self::scalar_index_query(index, &request()),
            visitor,
        )
    }

    /// As [`Self::visit_prepared_scalar_index_ids`], with the rows a
    /// transaction has staged in place of the stored versions of them.
    ///
    /// # Errors
    /// Returns index read, request-control, decoding, or visitor errors.
    #[doc(hidden)]
    pub fn visit_prepared_scalar_index_ids_with_staged<E: From<CassieError>>(
        &self,
        prepared: &PreparedScalarIndexScan,
        request: &ScalarIndexScanRequest,
        staged: Option<&dyn StagedIndexRows>,
        controls: &StorageRequestContext<'_>,
        mut visit: impl FnMut(String) -> Result<bool, E>,
    ) -> Result<(), E> {
        check_controls(controls)?;
        let tx = self.begin_database_readonly_tx(&prepared.database)?;
        let index = &prepared.index;
        let visit = |index: &IndexMeta, key: &[u8], raw_value: &[u8]| {
            id_hit(controls, index, key, raw_value, &mut |id| {
                visit(id.to_owned())
            })
        };
        match staged {
            Some(staged) => self.scan_staged_entries(&tx, index, request, staged, controls, visit),
            None => self.scan_resolved_entries(&tx, index, request, controls, visit),
        }
    }

    fn visit_scalar_entries<E: From<CassieError>>(
        &self,
        index: &IndexMeta,
        request: &ScalarIndexScanRequest,
        staged: Option<&dyn StagedIndexRows>,
        controls: &StorageRequestContext<'_>,
        visit: impl FnMut(&IndexMeta, &[u8], &[u8]) -> Result<bool, E>,
    ) -> Result<(), E> {
        let (tx, index) = self.resolve_scalar_read(index, controls)?;
        match staged {
            Some(staged) => self.scan_staged_entries(&tx, &index, request, staged, controls, visit),
            None => self.scan_resolved_entries(&tx, &index, request, controls, visit),
        }
    }

    fn resolve_scalar_read(
        &self,
        index: &IndexMeta,
        controls: &StorageRequestContext<'_>,
    ) -> Result<(crate::adapter::DataReadTransaction, IndexMeta), CassieError> {
        check_controls(controls)?;
        let collection = self.canonical_collection_name(&index.collection);
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        let index = self.resolve_scalar_scan_index(index, &collection, &tx)?;
        Ok((tx, index))
    }

    pub(super) fn scan_resolved_entries<E: From<CassieError>>(
        &self,
        tx: &crate::adapter::AdapterTransaction,
        index: &IndexMeta,
        request: &ScalarIndexScanRequest,
        controls: &StorageRequestContext<'_>,
        visit: impl FnMut(&IndexMeta, &[u8], &[u8]) -> Result<bool, E>,
    ) -> Result<(), E> {
        if request.limit == Some(0) {
            return Ok(());
        }

        let probe = Self::probe_key(tx, index, request)?;
        self.scan_probe(tx, index, request, controls, probe.as_ref(), visit)
    }

    fn probe_key(
        tx: &crate::adapter::AdapterTransaction,
        index: &IndexMeta,
        request: &ScalarIndexScanRequest,
    ) -> Result<Option<ProbeKey>, CassieError> {
        if tx.heap_snapshot().is_none() {
            return Ok(None);
        }
        let (relation, index_id) = Self::scalar_index_storage_ids(index)?;
        Ok(ProbeKey::new(relation, index_id, request))
    }

    fn scan_probe<E: From<CassieError>>(
        &self,
        tx: &crate::adapter::AdapterTransaction,
        index: &IndexMeta,
        request: &ScalarIndexScanRequest,
        controls: &StorageRequestContext<'_>,
        probe: Option<&ProbeKey>,
        visit: impl FnMut(&IndexMeta, &[u8], &[u8]) -> Result<bool, E>,
    ) -> Result<(), E> {
        self.scan_with_key(
            tx,
            index,
            controls,
            probe.map(|probe| (probe.relation, probe.key.as_slice())),
            || Self::scalar_index_query(index, request),
            visit,
        )
    }

    fn scan_with_key<E: From<CassieError>>(
        &self,
        tx: &crate::adapter::AdapterTransaction,
        index: &IndexMeta,
        controls: &StorageRequestContext<'_>,
        probe: Option<(u64, &[u8])>,
        query: impl FnOnce() -> Result<Query, CassieError>,
        mut visit: impl FnMut(&IndexMeta, &[u8], &[u8]) -> Result<bool, E>,
    ) -> Result<(), E> {
        let snapshot = tx.heap_snapshot();
        if let (Some((epochs, epoch)), Some((relation, key))) = (snapshot, probe) {
            check_controls(controls)?;
            if let Some(recorded) = self.index_probe_cache.lookup(epochs, relation, key, epoch) {
                let mut visited = 0_usize;
                probe_cache::replay(&recorded, |key, raw_value| {
                    self.visit_entry(controls, &mut visited, index, key, raw_value, &mut visit)
                        .map(|flow| flow.is_continue())
                })
                .map_err(Folded::into_error)?;
                check_controls(controls)?;
                return Ok(());
            }
        }
        let query = query()?;
        check_controls(controls)?;
        let mut recorder = probe.map(|_| probe_cache::Recorder::default());
        let mut complete = true;
        let mut visited = 0_usize;
        tx.try_fold_scan(&query, (), |(), key, raw_value| {
            let flow =
                self.visit_entry(controls, &mut visited, index, key, raw_value, &mut visit)?;
            if let Some(recorder) = &mut recorder {
                recorder.push(key, raw_value);
            }
            complete &= flow.is_continue();
            Ok(flow)
        })
        .map_err(Folded::into_error)?;
        check_controls(controls)?;
        if let (true, Some((epochs, epoch)), Some((relation, key)), Some(recorded)) = (
            complete,
            snapshot,
            probe,
            recorder.and_then(probe_cache::Recorder::finish),
        ) {
            self.index_probe_cache
                .fill(epochs, relation, key, epoch, &recorded);
        }
        Ok(())
    }

    /// The per-entry work of a scan: controls, scan accounting, then `visit`.
    fn visit_entry<E>(
        &self,
        controls: &StorageRequestContext<'_>,
        visited: &mut usize,
        index: &IndexMeta,
        key: &[u8],
        raw_value: &[u8],
        visit: &mut impl FnMut(&IndexMeta, &[u8], &[u8]) -> Result<bool, E>,
    ) -> Result<ControlFlow<()>, Folded<E>> {
        // Cancellation is checked on every entry and the deadline clock
        // once per check interval, as the sequential lane reader does.
        if controls.is_canceled() {
            return Err(Folded::Storage(CassieError::QueryCanceled));
        }
        if visited.is_multiple_of(DEADLINE_CHECK_ENTRIES) && controls.is_timed_out() {
            return Err(Folded::Storage(CassieError::DeadlineExceeded));
        }
        *visited = visited.wrapping_add(1);
        self.record_query_scan_entry();
        if super::super::should_cancel_controlled_query_scan(controls) {
            return Err(Folded::Storage(CassieError::QueryCanceled));
        }
        Ok(if visit(index, key, raw_value).map_err(Folded::Visit)? {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(())
        })
    }

    fn resolve_scalar_scan_index(
        &self,
        index: &IndexMeta,
        collection: &str,
        tx: &crate::adapter::AdapterTransaction,
    ) -> Result<IndexMeta, CassieError> {
        let mut index = if index.storage_id().is_none() || index.relation_id().is_none() {
            Self::lookup_index_from_tx(tx, collection, &index.name)?
                .ok_or_else(|| CassieError::Parse(format!("index '{}' not found", index.name)))?
        } else {
            index.clone()
        };
        index.collection = collection.to_string();
        let schema = Self::row_schema_from_descriptor_tx(tx, collection)?;
        if index.jsonb_key_version().is_some() || self.has_jsonb_scalar_key(&index, &schema)? {
            return Err(CassieError::Unsupported(format!(
                "index '{}' has no supported JSONB scalar query path",
                index.name
            )));
        }
        if !Self::scalar_index_supports_storage(&index) {
            return Err(CassieError::Unsupported(format!(
                "scalar index '{}' is not storage-backed",
                index.name
            )));
        }
        Ok(index)
    }

    fn scalar_index_query(
        index: &IndexMeta,
        request: &ScalarIndexScanRequest,
    ) -> Result<Query, CassieError> {
        let ScanKeys {
            data_prefix,
            start_key,
            end_key,
        } = ScanKeys::of(index, request)?;
        let mut query = Query::new().prefix(data_prefix.into());
        if let Some(start_key) = start_key {
            query = query.start_key(start_key.into());
        }
        if let Some(end_key) = end_key {
            query = query.end_key(end_key.into());
        }
        if request.reverse {
            query = query.reverse();
        }
        if let Some(limit) = request.limit {
            query = query.limit(limit);
        }
        Ok(query)
    }
}

/// The keys a scan reads: from `start_key` up to `end_key`, below `data_prefix`.
pub(super) struct ScanKeys {
    pub(super) data_prefix: Vec<u8>,
    pub(super) start_key: Option<Vec<u8>>,
    pub(super) end_key: Option<Vec<u8>>,
}

impl ScanKeys {
    pub(super) fn of(
        index: &IndexMeta,
        request: &ScalarIndexScanRequest,
    ) -> Result<Self, CassieError> {
        let (relation_id, index_id) = Midge::scalar_index_storage_ids(index)?;
        let seek_prefix = key_encoding::scalar_index_seek_prefix(
            relation_id,
            index_id,
            &request.equality_prefix,
        )?;
        let (start_key, end_key) = key_encoding::scalar_index_query_bounds(
            &seek_prefix,
            request.lower_bound.as_ref(),
            request.upper_bound.as_ref(),
        )?;
        Ok(Self {
            data_prefix: Midge::scalar_index_data_prefix(relation_id, index_id),
            start_key,
            end_key,
        })
    }
}

pub(super) fn decode_scalar_index_id(index: &IndexMeta, key: &[u8]) -> Result<String, CassieError> {
    decode_scalar_index_id_ref(index, key).map(ToOwned::to_owned)
}

fn decode_scalar_index_id_ref<'a>(
    index: &IndexMeta,
    key: &'a [u8],
) -> Result<&'a str, CassieError> {
    key_encoding::utf8_last_component_ref(key)
        .ok_or_else(|| CassieError::Parse(format!("invalid scalar index key for '{}'", index.name)))
}

fn decode_scalar_index_hit(
    index: &IndexMeta,
    key: &[u8],
    raw_value: &[u8],
) -> Result<ScalarIndexScanHit, CassieError> {
    let id = decode_scalar_index_id(index, key)?;
    let fields = if raw_value.is_empty() {
        serde_json::Map::new()
    } else {
        decode_covering_fields(raw_value)?.into_iter().collect()
    };
    Ok(ScalarIndexScanHit { id, fields })
}

fn scalar_index_hit_variable_bytes(key: &[u8], raw_value: &[u8]) -> Result<usize, CassieError> {
    let fields = if raw_value.is_empty() {
        0
    } else {
        covering_fields_retained_bytes(raw_value)?
    };
    key.len().checked_add(fields).ok_or_else(|| {
        CassieError::ResourceLimit("scalar index hit accounting overflow".to_owned())
    })
}

/// Index entries between deadline checks; cancellation is checked on each.
const DEADLINE_CHECK_ENTRIES: usize = 64;

pub(super) fn check_controls(controls: &StorageRequestContext<'_>) -> Result<(), CassieError> {
    if controls.is_canceled() {
        return Err(CassieError::QueryCanceled);
    }
    if controls.is_timed_out() {
        return Err(CassieError::DeadlineExceeded);
    }
    Ok(())
}

/// A folded index scan's error: storage and controls, or the visitor's own.
enum Folded<E> {
    Storage(CassieError),
    Visit(E),
}

impl<E: From<CassieError>> Folded<E> {
    fn into_error(self) -> E {
        match self {
            Self::Storage(error) => E::from(error),
            Self::Visit(error) => error,
        }
    }
}

impl<E> From<cntryl_midge::MidgeError> for Folded<E> {
    fn from(error: cntryl_midge::MidgeError) -> Self {
        Self::Storage(CassieError::from(error))
    }
}
