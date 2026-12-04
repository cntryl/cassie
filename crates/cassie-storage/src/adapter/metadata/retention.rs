//! Current and durable retention policy metadata.

use super::super::{
    CassieError, Midge, RetentionPolicyMeta, StorageRequestContext, TransactionMode,
};

impl Midge {
    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn put_retention_policy(&self, metadata: &RetentionPolicyMeta) -> Result<(), CassieError> {
        let mut metadata = metadata.clone();
        metadata.name = self.canonical_collection_name(&metadata.name);
        metadata.collection = self.canonical_collection_name(&metadata.collection);
        let mut tx = self.begin_data_rw_tx_for(&metadata.collection)?;
        let value =
            serde_json::to_vec(&metadata).map_err(|error| CassieError::Parse(error.to_string()))?;
        tx.put(Self::retention_key(&metadata.name), value, None)
            .map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        Ok(())
    }

    ///
    /// # Errors
    /// Returns an error when retention metadata serialization fails.
    pub fn retention_policy_data_write(
        &self,
        metadata: &RetentionPolicyMeta,
    ) -> Result<(String, Vec<u8>, Vec<u8>), CassieError> {
        let mut metadata = metadata.clone();
        metadata.name = self.canonical_collection_name(&metadata.name);
        metadata.collection = self.canonical_collection_name(&metadata.collection);
        let database = crate::catalog::relation_database_name(&metadata.collection)
            .unwrap_or_else(|| self.default_database.clone());
        let value =
            serde_json::to_vec(&metadata).map_err(|error| CassieError::Parse(error.to_string()))?;
        Ok((database, Self::retention_key(&metadata.name), value))
    }

    /// Reads one policy from the current committed Data family of its expected owner.
    ///
    /// # Errors
    ///
    /// Returns an error if the request is interrupted or the policy cannot be read or decoded.
    pub fn current_retention_policy(
        &self,
        name: &str,
        collection: &str,
        context: &StorageRequestContext<'_>,
    ) -> Result<Option<RetentionPolicyMeta>, CassieError> {
        context.check_interruption()?;
        let collection = self.canonical_collection_name(collection);
        let database = crate::catalog::relation_database_name(&collection)
            .unwrap_or_else(|| self.default_database.clone());
        let tx = self.begin_raw_database_adapter_tx(&database, TransactionMode::ReadOnly)?;
        let Some(raw) = tx
            .get(&Self::retention_key(name))
            .map_err(CassieError::from)?
        else {
            return Ok(None);
        };
        context.check_interruption()?;
        let _memory = context
            .reserve(cassie_core::request::accounted::json::serialized_decode_bytes(raw.len())?)?;
        let metadata = serde_json::from_slice(&raw).map_err(|error| {
            CassieError::Parse(format!("invalid retention policy '{name}': {error}"))
        })?;
        context.check_interruption()?;
        Ok(Some(metadata))
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn list_retention_policies(&self) -> Result<Vec<RetentionPolicyMeta>, CassieError> {
        let entries = self.scan_database_families(&Self::retention_prefix())?;
        let mut out = Vec::with_capacity(entries.len());
        for (_key, raw_value) in entries {
            let Ok(record) = serde_json::from_slice(&raw_value) else {
                continue;
            };
            out.push(record);
        }
        Ok(out)
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn delete_retention_policy(&self, name: &str) -> Result<(), CassieError> {
        let canonical = self.canonical_collection_name(name);
        let existing = self
            .list_retention_policies()?
            .into_iter()
            .find(|policy| self.canonical_collection_name(&policy.name) == canonical);
        let (stored_name, collection) = existing.map_or_else(
            || (canonical.clone(), canonical.clone()),
            |policy| (policy.name, policy.collection),
        );
        self.delete_retention_policy_for_collection(&stored_name, &collection)
    }

    /// Deletes a validated stored policy directly from its owner's Data family.
    ///
    /// # Errors
    ///
    /// Returns an error if the metadata deletion cannot be committed.
    pub fn delete_retention_policy_for_collection(
        &self,
        name: &str,
        collection: &str,
    ) -> Result<(), CassieError> {
        let mut tx = self.begin_data_rw_tx_for(collection)?;
        tx.delete(Self::retention_key(name))
            .map_err(CassieError::from)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        Ok(())
    }
}
