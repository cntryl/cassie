//! Atomically repair time-series state with bounded caller and native write ownership.

use super::{key_encoding, metadata, CassieError, IndexMeta, Midge, Query, RowDecode};
use crate::adapter::{
    AccountedDocument, AdapterTransaction, OrderedRowScanRequest, QueryMemoryReservation,
    StorageRequestContext,
};

pub(super) fn repair_time_series_restart(
    midge: &Midge,
    index: &IndexMeta,
    controls: &StorageRequestContext<'_>,
) -> Result<(), CassieError> {
    let collection = &index.collection;
    let (relation_id, index_id) = Midge::time_series_storage_ids(index)?;
    let current = midge.begin_data_readonly_tx_for(collection)?;
    let generation = Midge::load_collection_generation_from_tx(&current, collection)?;
    let mut repair = midge.begin_data_rw_tx_for(collection)?;
    let mut memory = controls.reserve_query_memory(0)?;
    let prefix = key_encoding::time_series_index_artifact_prefix(relation_id, index_id);
    let query = Query::new().prefix(prefix.into());
    for entry in current.scan(&query).map_err(CassieError::from)? {
        controls.check_interruption()?;
        let (key, raw) = entry.map_err(CassieError::from)?;
        reserve_mutation(&mut memory, key.len(), raw.len())?;
        repair.delete(key.to_vec()).map_err(CassieError::from)?;
    }

    let mut total = 0u64;
    let mut rewrite = |row: &AccountedDocument| -> Result<(), CassieError> {
        let document = row.document();
        let bytes = cassie_core::request::accounted::json::retained_bytes(&document.payload)?;
        let _scratch = controls.reserve_query_memory(
            bytes
                .checked_mul(8)
                .ok_or_else(super::restart::accounting_overflow)?,
        )?;
        let Some(entry) = Midge::time_series_index_entry(index, &document.id, &document.payload)?
        else {
            return Ok(());
        };
        let count_key = key_encoding::time_series_index_bucket_count_key(
            relation_id,
            index_id,
            &entry.bucket.partition,
            entry.bucket.start_seconds,
        );
        append_entry(&mut repair, &mut memory, entry.key, count_key)?;
        total = total
            .checked_add(1)
            .ok_or_else(super::restart::accounting_overflow)?;
        Ok(())
    };
    if midge.collection_uses_column_store(collection)? {
        let mut cursor = midge
            .open_row_cursor(collection, RowDecode::Full)?
            .ok_or_else(|| {
                CassieError::Execution("time-series repair lost its row cursor".to_owned())
            })?;
        while let Some(row) = cursor.next_accounted_document(midge, controls)? {
            rewrite(&row)?;
        }
    } else {
        let mut cursor = midge.open_controlled_ordered_row_cursor(
            OrderedRowScanRequest {
                collection,
                decode: RowDecode::Full,
                start_bound: None,
                end_bound: None,
                limit: None,
                reverse: false,
            },
            controls,
        )?;
        while let Some(row) = cursor.next_accounted_document(midge, controls)? {
            rewrite(&row)?;
        }
    }

    let manifest_key = key_encoding::time_series_index_manifest_key(relation_id, index_id);
    let manifest = metadata::encode_manifest(&metadata::TimeSeriesManifest {
        version: metadata::FORMAT_VERSION,
        generation,
        total_membership: total,
    })?;
    reserve_mutation(&mut memory, manifest_key.len(), manifest.len())?;
    repair
        .put(manifest_key, manifest, None)
        .map_err(CassieError::from)?;
    controls.check_interruption()?;
    repair
        .commit(midge.write_options_buffered())
        .map_err(CassieError::from)
}

fn append_entry(
    repair: &mut AdapterTransaction,
    memory: &mut QueryMemoryReservation,
    row_key: Vec<u8>,
    count_key: Vec<u8>,
) -> Result<(), CassieError> {
    let previous = repair.get(&count_key).map_err(CassieError::from)?;
    let count = previous
        .as_deref()
        .map(metadata::decode_count)
        .transpose()?
        .unwrap_or(0);
    let next = count
        .checked_add(1)
        .ok_or_else(super::restart::accounting_overflow)?;
    reserve_mutation(memory, row_key.len(), 0)?;
    if previous.is_none() {
        reserve_mutation(memory, count_key.len(), size_of::<u64>())?;
    }
    repair
        .put(row_key, Vec::new(), None)
        .map_err(CassieError::from)?;
    repair
        .put(count_key, metadata::encode_count(next).to_vec(), None)
        .map_err(CassieError::from)
}

fn reserve_mutation(
    memory: &mut QueryMemoryReservation,
    key: usize,
    value: usize,
) -> Result<(), CassieError> {
    let bytes = key
        .checked_add(value)
        .and_then(|bytes| bytes.checked_mul(2))
        .and_then(|bytes| bytes.checked_add(512))
        .ok_or_else(super::restart::accounting_overflow)?;
    memory.try_grow(bytes).map_err(CassieError::from)
}
