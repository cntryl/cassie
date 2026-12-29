//! Deferred hash maintenance over the existing durable maintenance markers.

use cntryl_lexkey::LexKey;
use cntryl_midge::DurabilityPolicy;

use crate::adapter::commit_source::{CommitSource, CommitSourceScope};
use crate::catalog::{canonical_relation_name, ProjectionMeta};

use super::{
    check_projection_hash_maintenance_failure_point, BufferedHashFinish, CassieError,
    HashDebtCleanup, Midge, ObservedHashDebt, PROJECTION_HASH_ARTIFACT,
};

type ProjectionHashDebtPage = (Vec<String>, Option<Vec<u8>>);

impl Midge {
    /// Refreshes the column artifacts after a SQL write whose hash debt a server owns.
    ///
    /// # Errors
    /// Returns an error when the table generation or column-batch refresh fails.
    #[doc(hidden)]
    pub fn refresh_replayable_sql_column_maintenance_after_commit(
        &self,
        collection: &str,
        changed_ids: &[String],
    ) -> Result<(), CassieError> {
        let generation = self.collection_generation(collection)?;
        self.refresh_column_maintenance_after_commit(collection, generation, changed_ids)
    }

    /// Returns projection hash debt from a page of at most `limit` maintenance keys.
    ///
    /// A page can contain no hash debt and still have an exclusive continuation.
    ///
    /// # Errors
    /// Returns an error when the database family or native scan cannot be read.
    #[doc(hidden)]
    pub fn scan_projection_hash_debt_page(
        &self,
        database: &str,
        after: Option<&[u8]>,
        limit: usize,
    ) -> Result<ProjectionHashDebtPage, CassieError> {
        if limit == 0 {
            return Ok((Vec::new(), None));
        }
        let prefix = Self::maintenance_debt_prefix();
        let entries =
            self.raw_scan_database_page(database, &prefix, after, limit.saturating_add(1))?;
        let continuation = (entries.len() > limit).then(|| entries[limit - 1].0.clone());
        let collections = entries
            .into_iter()
            .take(limit)
            .filter_map(|(key, _)| hash_collection(database, key.strip_prefix(prefix.as_slice())?))
            .collect();
        Ok((collections, continuation))
    }

    /// Attempts one bounded Buffered publication with the collection gate held.
    ///
    /// `false` requests another pass. Legacy, mismatched, or untrusted markers
    /// are left to startup recovery or explicit repair, without repeated attempts
    /// by the live worker. `publish` is called only for a confirmed retirement and
    /// while the validated collection gate is still held.
    ///
    /// # Errors
    /// Returns an error when storage access or publication fails, including when
    /// an unknown outcome requires recovery.
    #[doc(hidden)]
    pub fn try_finish_deferred_projection_hashes(
        &self,
        collection: &str,
        publish: impl FnOnce(ProjectionMeta),
    ) -> Result<bool, CassieError> {
        self.check_storage_recovery_required()?;
        if self.has_staged_transactional_ddl_scope()
            || self.write_options_buffered().policy() != DurabilityPolicy::Buffered
        {
            return Ok(true);
        }
        let collection = self.canonical_collection_name(collection);
        let gate = self.collection_write_gate(&collection);
        let Some(_guard) = gate.try_lock() else {
            return Ok(false);
        };
        // The transaction that observes the marker also fences its native
        // sequence when publishing, including replacements with identical bytes.
        let tx = self.begin_data_rw_tx_for(&collection)?;
        if !tx.publishes_natively() {
            return Ok(true);
        }
        let generation = Self::load_collection_generation_from_tx(&tx, &collection)?;
        let Some(debt) = ObservedHashDebt::read(&tx, &collection, generation)? else {
            return Ok(true);
        };
        let Some(delta) = debt.pending_delta() else {
            return Ok(true);
        };
        let (Some(schema), Some(metadata)) = (
            Self::load_row_schema_from_tx(&tx, &collection)?,
            Self::load_projection_metadata_from_tx(&tx, &collection)?,
        ) else {
            return Ok(true);
        };
        let base_rows = metadata.hashes.rows.row_count;
        let Some(row_count) = base_rows.checked_add_signed(delta) else {
            return Ok(true);
        };
        if metadata.collection != collection || tx.get(&Self::root_hash_key(&collection))?.is_some()
        {
            return Ok(true);
        }

        let _source = CommitSourceScope::enter(CommitSource::HashMaintenance);
        check_projection_hash_maintenance_failure_point()?;
        let finish = BufferedHashFinish {
            relation: schema.relation_id,
            coalesce: true,
            debt: Some(debt),
        };
        let cleanup = self.publish_deferred_hashes(
            &collection,
            tx,
            &schema,
            &finish,
            (base_rows, row_count),
        )?;
        let Some(cleanup) = cleanup else {
            return Ok(true);
        };
        if !matches!(cleanup, HashDebtCleanup::Staged) {
            return Ok(false);
        }

        let confirmed = self.begin_data_readonly_tx_for(&collection)?;
        let current_generation = Self::load_collection_generation_from_tx(&confirmed, &collection)?;
        if ObservedHashDebt::read(&confirmed, &collection, current_generation)?.is_some() {
            return Ok(false);
        }
        let current_schema = Self::load_row_schema_from_tx(&confirmed, &collection)?;
        if current_generation == generation && current_schema.as_ref() == Some(&schema) {
            if let Some(metadata) = Self::load_projection_metadata_from_tx(&confirmed, &collection)?
            {
                publish(metadata);
            }
        }
        Ok(true)
    }
}

fn hash_collection(database: &str, key_suffix: &[u8]) -> Option<String> {
    let mut components = key_suffix.split(|byte| *byte == LexKey::SEPARATOR);
    let (Some(schema), Some(name), Some(artifact), None) = (
        components.next(),
        components.next(),
        components.next(),
        components.next(),
    ) else {
        return None;
    };
    if artifact != PROJECTION_HASH_ARTIFACT.as_bytes() || schema.is_empty() || name.is_empty() {
        return None;
    }
    Some(canonical_relation_name(
        &database.to_ascii_lowercase(),
        std::str::from_utf8(schema).ok()?,
        std::str::from_utf8(name).ok()?,
    ))
}

#[cfg(test)]
mod tests;
