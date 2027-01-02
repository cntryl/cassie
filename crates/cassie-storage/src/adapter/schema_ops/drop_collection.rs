//! Unlink collection names separately from deferred physical relation cleanup.

use crate::adapter::schema_cleanup::{PendingSchemaCleanup, PendingSchemaCleanupAction};

use super::{
    check_collection_drop_failure_point, collect_scan, key_encoding, schema_ops_helpers,
    CassieError, Midge, Query, RetentionPolicyMeta,
};
use cassie_sql::rollup_declarations::RollupState;

/// Keys that one commit of a cleanup deletes at most.
const CLEANUP_BATCH_KEYS: usize = 5_000;
/// Bytes that one batch of a cleanup reads before it stops to add keys.
const CLEANUP_BATCH_BYTES: usize = 4 * 1024 * 1024;
const CLEANUP_FLUSH_INTERVAL_BATCHES: usize = 10;

/// What happens to the stored rollups of a table whose descriptor is removed.
#[derive(Clone, Copy)]
enum DependentRollups {
    /// The table is gone. A later table with its name must not answer queries
    /// from them.
    Drop,
    /// The table is made anew at once, with a generation that starts over, so
    /// that the generation alone does not show that their rows are old.
    MarkStale,
}

impl Midge {
    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn drop_collection(&self, name: &str) -> Result<(), CassieError> {
        self.drop_collection_now(name, DependentRollups::Drop)
    }

    /// Drops a maintained output that the caller makes anew. The rollups built
    /// on it stay and are stale.
    ///
    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn drop_replaced_collection(&self, name: &str) -> Result<(), CassieError> {
        self.drop_collection_now(name, DependentRollups::MarkStale)
    }

    fn drop_collection_now(
        &self,
        name: &str,
        rollups: DependentRollups,
    ) -> Result<(), CassieError> {
        let name_storage = self.canonical_collection_name(name);
        let name = name_storage.as_str();
        let write_gate = self.collection_write_gate(name);
        let _write_guard = write_gate.lock();
        self.ensure_no_pending_table_publication(name, true)?;
        let relation_id = self.unlink_collection_metadata(name, rollups)?;
        check_collection_drop_failure_point()?;
        self.delete_collection_data(name, relation_id)
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn defer_drop_collection(
        &self,
        table: &str,
        blocked_by_epoch: u64,
    ) -> Result<(), CassieError> {
        let table = self.canonical_collection_name(table);
        let gate = self.collection_write_gate(&table);
        let _guard = gate.lock();
        self.ensure_no_pending_table_publication(&table, true)?;
        if self.collection_schema(&table).is_none() {
            return Err(CassieError::CollectionNotFound(table));
        }
        let relation_id = self.row_schema(&table)?.relation_id;
        if relation_id == 0 {
            return Err(CassieError::Unsupported(
                "deferred collection drop requires a persisted relation identity".to_string(),
            ));
        }
        self.save_pending_schema_cleanup(&PendingSchemaCleanup {
            cleanup_id: uuid::Uuid::new_v4().to_string(),
            blocked_by_epoch,
            action: PendingSchemaCleanupAction::Table {
                table: table.clone(),
                relation_id,
            },
        })?;
        if self.has_staged_transactional_ddl_scope() {
            // Free the private name for a new identity without reclaiming the
            // retired relation's physical data before its readers finish.
            self.unlink_collection_metadata(&table, DependentRollups::Drop)?;
            self.delete_collection_data_parts(&table, None, true)?;
        }
        Ok(())
    }

    /// Frees `name` when a deferred `DROP TABLE` still owns its storage metadata.
    ///
    /// A deferred drop leaves the descriptor in place so pinned readers keep
    /// working. A new table created under the same name must not inherit that
    /// descriptor (and relation identity), or the pending cleanup would later
    /// delete the new table. The caller owns the collection's write gate.
    pub(in crate::adapter) fn release_name_of_pending_dropped_collection(
        &self,
        name: &str,
    ) -> Result<(), CassieError> {
        let Some(current) = self.current_collection_relation_id_for_cleanup(name)? else {
            return Ok(());
        };
        let drop_pending = self.pending_schema_cleanups()?.iter().any(|cleanup| {
            matches!(
                &cleanup.action,
                PendingSchemaCleanupAction::Table {
                    table,
                    relation_id,
                } if *relation_id == current
                    && self.canonical_collection_name(table).eq_ignore_ascii_case(name)
            )
        });
        if drop_pending {
            self.ensure_no_pending_table_publication(name, true)?;
            self.unlink_collection_metadata(name, DependentRollups::Drop)?;
            self.delete_collection_data_parts(name, None, true)?;
        }
        Ok(())
    }

    /// Drops the rollup `name` with its `output` table. One commit removes the
    /// record, unlinks the table and leaves the cleanup of its rows, so a stop
    /// at any point leaves the whole rollup or nothing that a startup keeps.
    ///
    /// # Errors
    ///
    /// Returns an error when the rollup is still there as a whole.
    pub fn drop_rollup(
        &self,
        name: &str,
        output: &str,
        blocked_by_epoch: u64,
    ) -> Result<(), CassieError> {
        let output = self.canonical_collection_name(output);
        let gate = self.collection_write_gate(&output);
        let _guard = gate.lock();
        let mut tx = self.begin_data_rw_tx_for(&output)?;
        if tx
            .get(&Self::collection_schema_key(&output))
            .map_err(CassieError::from)?
            .is_none()
        {
            drop(tx);
            return self.delete_rollup(name);
        }
        self.ensure_no_pending_table_publication(&output, true)?;
        let relation_id = Self::unlink_collection_in(&mut tx, &output, DependentRollups::Drop)?;
        let cleanup = PendingSchemaCleanup {
            cleanup_id: uuid::Uuid::new_v4().to_string(),
            blocked_by_epoch,
            action: PendingSchemaCleanupAction::Table {
                table: output.clone(),
                relation_id,
            },
        };
        let value =
            serde_json::to_vec(&cleanup).map_err(|error| CassieError::Parse(error.to_string()))?;
        tx.put(
            Self::schema_cleanup_key(&output, &cleanup.cleanup_id),
            value,
            None,
        )
        .map_err(CassieError::from)?;
        // A rollup and its source are always in one database, and so in one family.
        tx.delete(Self::rollup_key(&self.canonical_collection_name(name)))
            .map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        if self.has_staged_transactional_ddl_scope() {
            return self.delete_collection_data_parts(&output, None, true);
        }
        let completed = check_collection_drop_failure_point()
            .and_then(|()| self.complete_pending_schema_cleanup(&cleanup));
        if let Err(error) = completed {
            tracing::warn!(
                rollup = name,
                %error,
                "the rows of a dropped rollup stay until the next cleanup"
            );
        }
        Ok(())
    }

    fn unlink_collection_metadata(
        &self,
        name: &str,
        rollups: DependentRollups,
    ) -> Result<u64, CassieError> {
        let mut schema_tx = self.begin_data_rw_tx_for(name)?;
        let relation_id = Self::unlink_collection_in(&mut schema_tx, name, rollups)?;
        schema_tx
            .commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        Ok(relation_id)
    }

    fn unlink_collection_in(
        schema_tx: &mut crate::adapter::AdapterTransaction,
        name: &str,
        rollups: DependentRollups,
    ) -> Result<u64, CassieError> {
        let schema_key = Self::collection_schema_key(name);
        if schema_tx
            .get(&schema_key)
            .map_err(CassieError::from)?
            .is_none()
        {
            return Err(CassieError::CollectionNotFound(name.to_string()));
        }
        let relation_id = Self::load_row_schema_from_tx(schema_tx, name)?
            .ok_or_else(|| CassieError::Parse("missing row schema metadata".to_string()))?
            .relation_id;
        if relation_id == 0 {
            return Err(CassieError::Unsupported(
                "collection drop requires a persisted relation identity".to_string(),
            ));
        }

        let vector_prefix = Self::vector_index_collection_prefix(name);
        let vector_indexes = collect_scan(
            schema_tx
                .scan(&Query::new().prefix(vector_prefix.into()))
                .map_err(CassieError::from)?,
        )?;
        let mut vector_keys = Vec::new();
        for (key, _value) in vector_indexes {
            vector_keys.push(key);
        }
        for key in vector_keys {
            schema_tx.delete(key).map_err(CassieError::from)?;
        }

        let index_prefix = Self::index_collection_prefix(name);
        let index_scan = collect_scan(
            schema_tx
                .scan(&Query::new().prefix(index_prefix.into()))
                .map_err(CassieError::from)?,
        )?;
        let mut index_keys = Vec::new();
        for (key, _) in index_scan {
            index_keys.push(key);
        }
        for key in index_keys {
            schema_tx.delete(key).map_err(CassieError::from)?;
        }
        let retention_scan = collect_scan(
            schema_tx
                .scan(&Query::new().prefix(Self::retention_prefix().into()))
                .map_err(CassieError::from)?,
        )?;
        let mut retention_keys = Vec::new();
        for (key, value) in retention_scan {
            let Ok(policy) = serde_json::from_slice::<RetentionPolicyMeta>(&value) else {
                continue;
            };
            if policy.collection == name {
                retention_keys.push(key);
            }
        }
        for key in retention_keys {
            schema_tx.delete(key).map_err(CassieError::from)?;
        }
        for (key, mut rollup) in schema_ops_helpers::collection_rollups(schema_tx, name)? {
            match rollups {
                DependentRollups::Drop => schema_tx.delete(key).map_err(CassieError::from)?,
                DependentRollups::MarkStale => {
                    rollup.state = RollupState::Stale;
                    let value = serde_json::to_vec(&rollup)
                        .map_err(|error| CassieError::Parse(error.to_string()))?;
                    schema_tx.put(key, value, None).map_err(CassieError::from)?;
                }
            }
        }
        Self::delete_collection_metadata_to_tx(schema_tx, name)?;

        schema_tx
            .delete(Self::constraints_key(name))
            .map_err(CassieError::from)?;
        schema_tx
            .delete(Self::row_schema_key(name))
            .map_err(CassieError::from)?;
        schema_tx
            .delete(Self::projection_key(name))
            .map_err(CassieError::from)?;
        Self::delete_projection_event_ledger(schema_tx, name)?;
        schema_tx
            .delete(Self::cardinality_key(name))
            .map_err(CassieError::from)?;

        let mut collections = Self::load_collections(schema_tx)?;
        collections.retain(|entry| entry != name);
        Self::save_collections(schema_tx, &collections)?;
        schema_tx.delete(schema_key).map_err(CassieError::from)?;
        Ok(relation_id)
    }

    pub(in crate::adapter) fn delete_collection_data(
        &self,
        name: &str,
        relation_id: u64,
    ) -> Result<(), CassieError> {
        self.delete_collection_data_parts(name, Some(relation_id), true)
    }

    pub(in crate::adapter) fn delete_retired_collection_data(
        &self,
        name: &str,
        relation_id: u64,
    ) -> Result<(), CassieError> {
        self.delete_collection_data_parts(name, Some(relation_id), false)
    }

    /// Deletes the keys below `prefix` in bounded commits, so that other
    /// commits get their turn and memory does not depend on the table's size.
    /// The caller owns the collection's write gate. A crash leaves the rest to
    /// the pending cleanup.
    fn delete_dropped_data_in_batches(&self, name: &str, prefix: &[u8]) -> Result<(), CassieError> {
        let mut batches = 0_usize;
        // Each batch starts behind the last one, not at the keys just deleted.
        let mut start = prefix.to_vec();
        loop {
            let mut keys = Vec::new();
            let mut bytes = 0_usize;
            {
                let tx = self.begin_data_readonly_tx_for(name)?;
                let query = Query::new()
                    .prefix(prefix.to_vec().into())
                    .start_key(start.clone().into())
                    .limit(CLEANUP_BATCH_KEYS);
                for entry in tx.scan(&query).map_err(CassieError::from)? {
                    let (key, value) = entry.map_err(CassieError::from)?;
                    bytes = bytes.saturating_add(key.len()).saturating_add(value.len());
                    keys.push(key.to_vec());
                    if bytes >= CLEANUP_BATCH_BYTES {
                        break;
                    }
                }
            }
            let Some(last) = keys.last() else {
                return Ok(());
            };
            start.clone_from(last);
            start.push(0);
            self.commit_index_build_batch(name, |tx| {
                keys.iter()
                    .try_for_each(|key| tx.delete(key.clone()).map_err(CassieError::from))
            })?;
            batches += 1;
            #[cfg(test)]
            cleanup_observation::after_batch()?;
            if batches.is_multiple_of(CLEANUP_FLUSH_INTERVAL_BATCHES) {
                self.flush_index_build(name)?;
            }
        }
    }

    fn delete_collection_data_parts(
        &self,
        name: &str,
        relation_id: Option<u64>,
        remove_name_keys: bool,
    ) -> Result<(), CassieError> {
        if relation_id == Some(0) {
            return Err(CassieError::Unsupported(
                "collection cleanup requires a persisted relation identity".to_string(),
            ));
        }
        let mut data_prefixes = Vec::new();
        if let Some(relation_id) = relation_id {
            data_prefixes.extend([
                Self::row_prefix(relation_id),
                Self::scalar_index_collection_prefix(relation_id),
                Self::time_series_index_collection_prefix(relation_id),
                Self::fulltext_index_collection_prefix(relation_id),
                Self::normalized_vector_collection_prefix(relation_id),
                Self::vector_index_state_prefix(relation_id),
                Self::column_batch_collection_prefix(relation_id),
                Self::column_store_collection_prefix(relation_id),
            ]);
        }
        if remove_name_keys {
            data_prefixes.extend([
                Self::doc_prefix(name),
                key_encoding::unique_constraint_reservation_prefix(name),
                key_encoding::unique_index_reservation_prefix(name),
                key_encoding::generated_unique_index_reservations_prefix(name),
                Self::row_hash_prefix(name),
                Self::range_hash_prefix(name),
            ]);
        }
        // The staged changes of an open transaction become one commit anyway.
        if relation_id.is_some() && !self.has_staged_transactional_ddl_scope() {
            for prefix in data_prefixes.drain(..) {
                self.delete_dropped_data_in_batches(name, &prefix)?;
            }
            if !remove_name_keys {
                return Ok(());
            }
        }
        let mut data_tx = self.begin_data_rw_tx_for(name)?;
        let mut document_keys = Vec::new();
        for data_prefix in data_prefixes {
            let documents = collect_scan(
                data_tx
                    .scan(&Query::new().prefix(data_prefix.into()))
                    .map_err(CassieError::from)?,
            )?;
            for (key, _value) in documents {
                document_keys.push(key);
            }
        }

        for key in document_keys {
            data_tx.delete(key).map_err(CassieError::from)?;
        }
        if !remove_name_keys {
            return data_tx
                .commit(self.write_options_buffered())
                .map_err(CassieError::from);
        }
        let debt_entries = collect_scan(
            data_tx
                .scan(&Query::new().prefix(Self::maintenance_debt_prefix().into()))
                .map_err(CassieError::from)?,
        )?;
        for (key, value) in debt_entries {
            let collection_matches = serde_json::from_slice::<serde_json::Value>(&value)
                .ok()
                .and_then(|debt| {
                    debt.get("collection")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                })
                .is_some_and(|collection| collection == name);
            if collection_matches {
                data_tx.delete(key).map_err(CassieError::from)?;
            }
        }
        data_tx
            .delete(Self::collection_generation_key(name))
            .map_err(CassieError::from)?;
        data_tx
            .delete(Self::root_hash_key(name))
            .map_err(CassieError::from)?;
        data_tx
            .commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }
}

/// Runs a test's code once, after the next batch of a cleanup on this thread.
#[cfg(test)]
pub(in crate::adapter) mod cleanup_observation {
    use super::CassieError;

    type Observer = Box<dyn FnOnce() -> Result<(), CassieError>>;

    thread_local! {
        static NEXT: std::cell::RefCell<Option<Observer>> = const {
            std::cell::RefCell::new(None)
        };
    }

    pub(in crate::adapter) fn set(observer: impl FnOnce() -> Result<(), CassieError> + 'static) {
        NEXT.with(|next| *next.borrow_mut() = Some(Box::new(observer)));
    }

    pub(super) fn after_batch() -> Result<(), CassieError> {
        let observer = NEXT.with(|next| next.borrow_mut().take());
        observer.map_or(Ok(()), |observer| observer())
    }
}
