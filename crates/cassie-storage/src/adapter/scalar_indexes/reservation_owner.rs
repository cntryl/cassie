use super::super::{key_encoding, CassieError, Midge};

impl Midge {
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
        let stored;
        let index =
            if index.jsonb_key_version().is_some() || self.has_jsonb_scalar_query_key(index)? {
                stored = self.get_index(&collection, &index.name)?;
                let resolved = stored.as_ref().unwrap_or(index);
                self.require_current_jsonb_unique_index(resolved, &self.row_schema(&collection)?)?;
                if index.jsonb_key_version() != resolved.jsonb_key_version() {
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
        let tx = self.begin_data_readonly_tx_for(&collection)?;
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
