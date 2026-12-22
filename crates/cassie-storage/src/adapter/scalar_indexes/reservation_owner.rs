use super::super::{key_encoding, CassieError, Midge};

impl Midge {
    /// The stored row that holds `value` in a single-column unique constraint.
    ///
    /// Every write reserves its value in the same commit as its row, and adding
    /// a constraint reserves the existing rows' values before it takes effect,
    /// so a missing reservation means that no stored row holds the value.
    ///
    /// # Errors
    /// Returns an error when a reservation key cannot be encoded, read, or decoded.
    pub fn unique_constraint_reservation_owner(
        &self,
        collection: &str,
        field: &str,
        value: &serde_json::Value,
    ) -> Result<Option<String>, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let key = key_encoding::unique_constraint_reservation_key(&collection, field, value)?;
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        let Some(owner) = tx.get(&key).map_err(CassieError::from)? else {
            return Ok(None);
        };
        String::from_utf8(owner.to_vec()).map(Some).map_err(|_| {
            CassieError::Parse(format!(
                "unique column '{field}' has a non-UTF-8 reservation owner"
            ))
        })
    }

    /// The stored row that holds `values` in a unique scalar index.
    ///
    /// # Errors
    /// Returns an error when a reservation key cannot be encoded, read, or decoded.
    pub fn unique_scalar_index_reservation_owner(
        &self,
        collection: &str,
        index: &crate::catalog::IndexMeta,
        values: &[serde_json::Value],
    ) -> Result<Option<String>, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        let schema = Self::row_schema_from_descriptor_tx(&tx, &collection)?;
        let stored;
        let index =
            if index.jsonb_key_version().is_some() || self.has_jsonb_scalar_key(index, &schema)? {
                stored = Self::lookup_index_from_tx(&tx, &collection, &index.name)?;
                let resolved = stored.as_ref().unwrap_or(index);
                self.require_current_jsonb_unique_index(resolved, &schema)?;
                if index.jsonb_key_version() != resolved.jsonb_key_version()
                    || index
                        .storage_id()
                        .is_some_and(|id| resolved.storage_id() != Some(id))
                {
                    return Err(CassieError::LegacyJsonbIndex(index.name.clone()));
                }
                resolved
            } else {
                index
            };
        let key = key_encoding::unique_index_reservation_key_for(
            &collection,
            index
                .reservation_identity_details()
                .map_err(CassieError::Parse)?,
            values,
        )?;
        let Some(owner) = tx.get(&key).map_err(CassieError::from)? else {
            return Ok(None);
        };
        String::from_utf8(owner.to_vec()).map(Some).map_err(|_| {
            CassieError::Parse(format!(
                "unique scalar index '{}' has a non-UTF-8 reservation owner",
                index.name
            ))
        })
    }
}
