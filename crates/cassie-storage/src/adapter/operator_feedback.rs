use super::{check_operator_feedback_persistence_failure_point, CassieError, Midge, StorageFamily};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredRuntimeFeedbackRecord {
    key: crate::runtime_feedback::RuntimeFeedbackKey,
    record: crate::runtime_feedback::RuntimeFeedbackRecord,
}

impl Midge {
    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn list_runtime_feedback_records(
        &self,
    ) -> Result<
        Vec<(
            crate::runtime_feedback::RuntimeFeedbackKey,
            crate::runtime_feedback::RuntimeFeedbackRecord,
        )>,
        CassieError,
    > {
        let entries =
            self.raw_scan_prefix(StorageFamily::Schema, &Self::runtime_feedback_prefix())?;
        let mut out = Vec::with_capacity(entries.len());
        for (_key, raw_value) in entries {
            let Ok(record) = serde_json::from_slice::<StoredRuntimeFeedbackRecord>(&raw_value)
            else {
                continue;
            };
            out.push((record.key, record.record));
        }
        out.sort_by_key(|entry| entry.1.last_seen_ms);
        Ok(out)
    }

    ///
    /// # Errors
    /// Returns an error when the feedback mutation cannot be validated or persisted.
    pub fn apply_runtime_feedback_mutation(
        &self,
        mutation: &crate::runtime_feedback::RuntimeFeedbackMutation,
    ) -> Result<(), CassieError> {
        check_operator_feedback_persistence_failure_point()?;
        if mutation.upserts.is_empty() && mutation.deletes.is_empty() {
            return Ok(());
        }

        let mut tx = self.begin_schema_rw_tx()?;
        for key in &mutation.deletes {
            tx.delete(Self::runtime_feedback_key(key))
                .map_err(CassieError::from)?;
        }
        for (key, record) in &mutation.upserts {
            let stored = StoredRuntimeFeedbackRecord {
                key: key.clone(),
                record: record.clone(),
            };
            let value = serde_json::to_vec(&stored)
                .map_err(|error| CassieError::Parse(error.to_string()))?;
            tx.put(Self::runtime_feedback_key(key), value, None)
                .map_err(CassieError::from)?;
        }
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn replace_runtime_feedback_records(
        &self,
        records: &[(
            crate::runtime_feedback::RuntimeFeedbackKey,
            crate::runtime_feedback::RuntimeFeedbackRecord,
        )],
    ) -> Result<(), CassieError> {
        let existing =
            self.raw_scan_prefix(StorageFamily::Schema, &Self::runtime_feedback_prefix())?;
        let mut tx = self.begin_schema_rw_tx()?;
        for (key, _value) in existing {
            tx.delete(key).map_err(CassieError::from)?;
        }
        for (key, record) in records {
            let stored = StoredRuntimeFeedbackRecord {
                key: key.clone(),
                record: record.clone(),
            };
            let value = serde_json::to_vec(&stored)
                .map_err(|error| CassieError::Parse(error.to_string()))?;
            tx.put(Self::runtime_feedback_key(key), value, None)
                .map_err(CassieError::from)?;
        }
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        Ok(())
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn clear_runtime_feedback_records(&self) -> Result<(), CassieError> {
        super::vector_indexes::retry_bulk_write_stall(|| self.replace_runtime_feedback_records(&[]))
    }
}
