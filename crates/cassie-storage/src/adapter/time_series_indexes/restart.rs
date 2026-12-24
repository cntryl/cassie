//! Startup integrity verification over one generation and bounded scratch.

use std::collections::HashSet;
use std::mem::size_of;

use super::{
    key_encoding, metadata, BucketIdentity, CassieError, IndexMeta, Midge, Query, RowDecode,
};
use crate::adapter::databases::staged_scope::with_staged_database;
use crate::adapter::{
    AdapterTransaction, QueryMemoryReservation, StagedDatabaseFamily, StorageRequestContext,
    UnrepairedIndex,
};
use crate::row_blob::RowSchema;

struct TimeSeriesRestartRead<'a, 'request> {
    tx: &'a AdapterTransaction,
    index: &'a IndexMeta,
    schema: RowSchema,
    projection: HashSet<String>,
    controls: &'a StorageRequestContext<'request>,
    relation_id: u64,
    index_id: u64,
    column_store: bool,
}

struct BucketCheck {
    bucket: BucketIdentity,
    remaining: u64,
    _memory: QueryMemoryReservation,
}

impl Midge {
    /// Reconciles the latest time-series membership against its source rows.
    ///
    /// # Errors
    /// Returns an error for invalid storage framing, exhausted request controls,
    /// or a derived index that cannot be repaired.
    pub fn reconcile_time_series_indexes(
        &self,
        controls: &StorageRequestContext<'_>,
    ) -> Result<(), CassieError> {
        for index in self
            .list_indexes()?
            .into_iter()
            .filter(Self::time_series_index_supports_storage)
        {
            controls.check_interruption()?;
            let index = self.resolved_time_series_index(&index)?;
            let gate = self.collection_write_gate(&index.collection);
            let _guard = gate.lock();
            self.repair_time_series_unless_current(&index, controls)?;
        }
        Ok(())
    }

    /// Reconciles the indexes of a database restored from an image, while
    /// nothing else can see it. The image may be from a version that left rows
    /// out of an index. An index whose check or repair a memory limit refuses
    /// is left unused and returned, as at startup.
    ///
    /// # Errors
    /// Returns every other error of the reconciliation. The caller then
    /// discards the staged database.
    pub fn reconcile_staged_time_series_indexes(
        &self,
        staged: &StagedDatabaseFamily,
        controls: &StorageRequestContext<'_>,
    ) -> Result<Vec<UnrepairedIndex>, CassieError> {
        with_staged_database(staged, || {
            let tx = self.begin_database_readonly_tx(&staged.metadata.name)?;
            let collections = Self::load_collections(&tx)?;
            self.reconcile_or_retire_time_series_indexes(controls, |index| {
                collections.contains(&index.collection)
            })
        })
    }

    pub(super) fn repair_time_series_unless_current(
        &self,
        index: &IndexMeta,
        controls: &StorageRequestContext<'_>,
    ) -> Result<(), CassieError> {
        if self.validate_time_series_restart(index, controls)? {
            return Ok(());
        }
        controls.check_interruption()?;
        super::repair::repair_time_series_restart(self, index, controls)
    }

    pub(super) fn validate_time_series_restart(
        &self,
        index: &IndexMeta,
        controls: &StorageRequestContext<'_>,
    ) -> Result<bool, CassieError> {
        let (relation_id, index_id) = Self::time_series_storage_ids(index)?;
        let tx = self.begin_data_readonly_tx_for(&index.collection)?;
        let manifest_key = key_encoding::time_series_index_manifest_key(relation_id, index_id);
        let Some(raw) = tx.get(&manifest_key).map_err(CassieError::from)? else {
            return Ok(false);
        };
        let _manifest_memory =
            controls.reserve_query_memory(checked_bytes(&[manifest_key.len(), raw.len()])?)?;
        let Ok(manifest) = metadata::decode_manifest(&raw) else {
            return Ok(false);
        };
        if manifest.version != metadata::FORMAT_VERSION
            || manifest.generation
                != Self::load_collection_generation_from_tx(&tx, &index.collection)?
        {
            return Ok(false);
        }
        let read = TimeSeriesRestartRead {
            tx: &tx,
            index,
            schema: self.row_schema(&index.collection)?,
            projection: indexed_fields(index),
            controls,
            relation_id,
            index_id,
            column_store: self.collection_uses_column_store(&index.collection)?,
        };
        Ok(read.bucket_total()? == Some(manifest.total_membership)
            && read.validate_memberships(manifest.total_membership)?
            && self.time_series_rows_have_entries(index, manifest.total_membership, controls)?)
    }

    /// Whether every row with a timestamp has an entry. Entries that match
    /// their rows do not show this: earlier versions gave no entry to the
    /// infinities and to some years.
    fn time_series_rows_have_entries(
        &self,
        index: &IndexMeta,
        entries: u64,
        controls: &StorageRequestContext<'_>,
    ) -> Result<bool, CassieError> {
        let mut rows = 0u64;
        self.scan_rows_until::<CassieError, _>(
            &index.collection,
            RowDecode::Full,
            controls,
            |row| {
                let _scratch = controls.reserve_query_memory(entry_scratch_bytes(
                    index,
                    &row.id,
                    &row.payload,
                )?)?;
                if Self::time_series_index_entry(index, &row.id, &row.payload)?.is_some() {
                    rows = rows.checked_add(1).ok_or_else(accounting_overflow)?;
                }
                Ok(rows <= entries)
            },
        )?;
        Ok(rows == entries)
    }
}

impl TimeSeriesRestartRead<'_, '_> {
    fn bucket_total(&self) -> Result<Option<u64>, CassieError> {
        let prefix =
            key_encoding::time_series_index_bucket_count_prefix(self.relation_id, self.index_id);
        let query = Query::new().prefix(prefix.clone().into());
        let mut total = 0u64;
        for entry in self.tx.scan(&query).map_err(CassieError::from)? {
            self.controls.check_interruption()?;
            let (key, raw) = entry.map_err(CassieError::from)?;
            let _memory = self
                .controls
                .reserve_query_memory(key_decode_bytes(key.len(), raw.len())?)?;
            let Some((partition, bucket)) =
                key_encoding::decode_time_series_bucket_count_key(&key, &prefix)
            else {
                return Ok(None);
            };
            let Ok(count) = metadata::decode_count(&raw) else {
                return Ok(None);
            };
            // A noncanonical key could make the same logical bucket appear
            // twice. Counts have exactly one canonical key per bucket.
            if count == 0
                || key_encoding::time_series_index_bucket_count_key(
                    self.relation_id,
                    self.index_id,
                    &partition,
                    bucket,
                ) != key.as_ref()
            {
                return Ok(None);
            }
            let Some(next) = total.checked_add(count) else {
                return Ok(None);
            };
            total = next;
        }
        Ok(Some(total))
    }

    fn validate_memberships(&self, expected_total: u64) -> Result<bool, CassieError> {
        let prefix = key_encoding::time_series_index_data_prefix(self.relation_id, self.index_id);
        let query = Query::new().prefix(prefix.clone().into());
        let mut bucket: Option<BucketCheck> = None;
        let mut seen = 0u64;
        for entry in self.tx.scan(&query).map_err(CassieError::from)? {
            self.controls.check_interruption()?;
            let (key, raw) = entry.map_err(CassieError::from)?;
            let _memory = self
                .controls
                .reserve_query_memory(key_decode_bytes(key.len(), raw.len())?)?;
            let (partition, start_seconds, id) = self.decode_member(&key, &prefix, &raw)?;

            if !self.member_matches_row(&id, &key)? {
                self.reject_duplicate_member(&query, &prefix, &id)?;
                return Ok(false);
            }
            if !bucket.as_ref().is_some_and(|active| {
                active.bucket.partition == partition && active.bucket.start_seconds == start_seconds
            }) {
                if bucket.as_ref().is_some_and(|active| active.remaining != 0) {
                    return Ok(false);
                }
                bucket = self.open_bucket(partition, start_seconds)?;
            }
            let Some(active) = bucket.as_mut().filter(|active| active.remaining != 0) else {
                return Ok(false);
            };
            active.remaining -= 1;
            seen = seen.checked_add(1).ok_or_else(accounting_overflow)?;
        }
        // Every visited bucket matched its positive count. Matching the sum of
        // all bucket counts also proves that no bucket was left unvisited.
        Ok(seen == expected_total && bucket.is_none_or(|bucket| bucket.remaining == 0))
    }

    fn decode_member(
        &self,
        key: &[u8],
        prefix: &[u8],
        raw: &[u8],
    ) -> Result<(String, i64, String), CassieError> {
        if !raw.is_empty() {
            return Err(CassieError::Parse(
                "time-series index values must be empty".to_owned(),
            ));
        }
        let (partition, bucket, _, nanos, id) =
            key_encoding::decode_time_series_entry_key(key, prefix).ok_or_else(|| {
                CassieError::Parse(format!(
                    "invalid time-series index key for '{}'",
                    self.index.name
                ))
            })?;
        if nanos >= 1_000_000_000 {
            return Err(CassieError::Parse("invalid timestamp".to_owned()));
        }
        Ok((partition, bucket, id))
    }

    fn reject_duplicate_member(
        &self,
        query: &Query,
        prefix: &[u8],
        invalid_id: &str,
    ) -> Result<(), CassieError> {
        // A row has exactly one canonical key. On the exceptional mismatch
        // path, distinguish duplicate IDs from ordinary dangling entries
        // without keeping a directory of every healthy row ID.
        let mut found = false;
        for entry in self.tx.scan(query).map_err(CassieError::from)? {
            self.controls.check_interruption()?;
            let (key, raw) = entry.map_err(CassieError::from)?;
            let _memory = self
                .controls
                .reserve_query_memory(key_decode_bytes(key.len(), raw.len())?)?;
            let (_, _, id) = self.decode_member(&key, prefix, &raw)?;
            if id == invalid_id && std::mem::replace(&mut found, true) {
                return Err(CassieError::Parse(
                    "duplicate time-series membership id".to_owned(),
                ));
            }
        }
        Ok(())
    }

    fn open_bucket(
        &self,
        partition: String,
        start_seconds: i64,
    ) -> Result<Option<BucketCheck>, CassieError> {
        let key = key_encoding::time_series_index_bucket_count_key(
            self.relation_id,
            self.index_id,
            &partition,
            start_seconds,
        );
        let Some(raw) = self.tx.get(&key).map_err(CassieError::from)? else {
            return Ok(None);
        };
        let Ok(remaining) = metadata::decode_count(&raw) else {
            return Ok(None);
        };
        let memory = self.controls.reserve_query_memory(partition.capacity())?;
        Ok(Some(BucketCheck {
            bucket: BucketIdentity {
                partition,
                start_seconds,
            },
            remaining,
            _memory: memory,
        }))
    }

    fn member_matches_row(&self, id: &str, key: &[u8]) -> Result<bool, CassieError> {
        if self.column_store {
            return self.column_member_matches_row(id, key);
        }
        let row_key = Midge::row_key(self.schema.relation_id, id);
        let raw = if let Some(raw) = self.tx.get(&row_key).map_err(CassieError::from)? {
            raw
        } else {
            let legacy_key = Midge::doc_key(&self.index.collection, id);
            let Some(raw) = self.tx.get(&legacy_key).map_err(CassieError::from)? else {
                return Ok(false);
            };
            raw
        };
        let bytes = super::super::streaming_scans::provisional_controlled_document_bytes(
            &self.schema,
            Some(&self.projection),
            false,
            row_key.len(),
            &raw[..],
        )?;
        let _memory = self.controls.reserve_query_memory(bytes)?;
        let payload = super::super::decode_projected_row_with_hooks(
            &self.schema,
            &raw,
            &self.projection,
            self.tx.value_hooks(),
        )?;
        self.key_matches_payload(id, key, &payload)
    }

    fn column_member_matches_row(&self, id: &str, key: &[u8]) -> Result<bool, CassieError> {
        use super::super::column_store::{column_payload_logical_len, validation};
        use cassie_sql::column_identifier::ColumnIdentifierPath;
        let collection = &self.index.collection;
        let marker_key = Midge::column_store_row_key(self.schema.relation_id, id);
        let Some(marker) = self.tx.get(&marker_key).map_err(CassieError::from)? else {
            return Ok(false);
        };
        let mut memory = self
            .controls
            .reserve_query_memory(checked_bytes(&[marker_key.len(), marker.len()])?)?;
        let marker_version = validation::decode_marker(collection, id, &marker)?;
        let mut payload = serde_json::Map::new();
        for field in self.schema.fields.iter().filter(|field| {
            !field.retired
                && self
                    .projection
                    .contains(&ColumnIdentifierPath::from_field_name(&field.name).lookup_key())
        }) {
            self.controls.check_interruption()?;
            let field_key =
                Midge::column_store_field_key(self.schema.relation_id, field.field_id, id);
            let Some(raw) = self.tx.get(&field_key).map_err(CassieError::from)? else {
                if validation::field_is_required(field, marker_version) {
                    return Err(validation::missing_field(collection, id, field));
                }
                continue;
            };
            memory.try_grow(super::controlled::column_candidate_field_bytes(
                field,
                field_key.len(),
                column_payload_logical_len(&raw),
            )?)?;
            if let Some(value) =
                validation::decode_field(collection, id, field, &raw, self.tx.value_hooks())?
            {
                payload.insert(field.name.clone(), value);
            }
        }
        self.key_matches_payload(id, key, &serde_json::Value::Object(payload))
    }

    fn key_matches_payload(
        &self,
        id: &str,
        key: &[u8],
        payload: &serde_json::Value,
    ) -> Result<bool, CassieError> {
        let _key_memory = self
            .controls
            .reserve_query_memory(entry_scratch_bytes(self.index, id, payload)?)?;
        Ok(Midge::time_series_index_entry(self.index, id, payload)?
            .is_some_and(|expected| expected.key == key))
    }
}

pub(super) fn indexed_fields(index: &IndexMeta) -> HashSet<String> {
    use cassie_sql::column_identifier::ColumnIdentifierPath;
    std::iter::once(super::time_series_timestamp_field(index))
        .chain(super::partition_fields(index))
        .map(|field| ColumnIdentifierPath::from_field_name(field).lookup_key())
        .collect()
}

pub(super) fn entry_scratch_bytes(
    index: &IndexMeta,
    id: &str,
    payload: &serde_json::Value,
) -> Result<usize, CassieError> {
    use cassie_core::request::accounted::retained::serialized_json_bytes;

    let mut parts = 0usize;
    let mut text_bytes = 0usize;
    for field in super::partition_fields(index) {
        let bytes = match super::payload_field(payload, field) {
            Some(serde_json::Value::String(text)) => text.len(),
            Some(value) => serialized_json_bytes(value)?,
            None => "null".len(),
        };
        parts = checked_bytes(&[parts, 1])?;
        text_bytes = checked_bytes(&[text_bytes, bytes.max(8), 1])?;
    }
    // The source row already has a decode reservation. Only partition text is
    // rendered here, then joined, copied into the bucket string and escaped
    // into keys. Repair can hold the membership key while building its count
    // key. Cover that overlap, geometric growth and doubled escapes.
    let joined = text_bytes.max("none".len());
    let key_text = checked_bytes(&[joined, id.len()])?
        .checked_mul(12)
        .ok_or_else(accounting_overflow)?;
    let component_slots = parts
        .checked_mul(3 * size_of::<String>())
        .ok_or_else(accounting_overflow)?;
    let width = index.options.get("bucket_width").map_or(0, String::len);
    // Fixed allowance includes initial String slots, timestamps and key prefixes.
    checked_bytes(&[key_text, component_slots, width, 1024])
}

fn key_decode_bytes(key: usize, raw: usize) -> Result<usize, CassieError> {
    checked_bytes(&[
        key.checked_mul(8).ok_or_else(accounting_overflow)?,
        raw,
        512,
    ])
}

fn checked_bytes(parts: &[usize]) -> Result<usize, CassieError> {
    parts.iter().try_fold(0usize, |total, part| {
        total.checked_add(*part).ok_or_else(accounting_overflow)
    })
}

pub(super) fn accounting_overflow() -> CassieError {
    CassieError::ResourceLimit("time-series restart verification size overflow".to_owned())
}
