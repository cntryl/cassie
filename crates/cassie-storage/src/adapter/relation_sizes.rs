//! The bytes that the keys and values of one relation take.
use cntryl_midge::Query;

use super::{key_encoding, CassieError, Midge, StorageRequestContext};
use crate::catalog::{IndexKind, IndexMeta};

/// The part of a table that a size counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationParts {
    /// The rows, with what reserves the keys of its constraints.
    Rows,
    Indexes,
    All,
}

impl Midge {
    /// The bytes of the keys and values that `parts` of a table hold. The scan stops
    /// when `controls` interrupt the request.
    ///
    /// # Errors
    /// Returns an error for a failed read or an interrupted request.
    pub fn relation_size(
        &self,
        collection: &str,
        parts: RelationParts,
        controls: Option<&StorageRequestContext<'_>>,
    ) -> Result<u64, CassieError> {
        let Some(relation_id) = self
            .collection_metadata(collection)?
            .map(|metadata| metadata.storage_id)
            .filter(|relation_id| *relation_id != 0)
        else {
            return Ok(0);
        };
        let mut prefixes = Vec::new();
        if parts != RelationParts::Indexes {
            prefixes.extend([
                Self::row_prefix(relation_id),
                Self::doc_prefix(collection),
                key_encoding::unique_constraint_reservation_prefix(collection),
                Self::row_hash_prefix(collection),
                Self::range_hash_prefix(collection),
                Self::column_store_collection_prefix(relation_id),
            ]);
        }
        if parts != RelationParts::Rows {
            prefixes.extend([
                Self::scalar_index_collection_prefix(relation_id),
                Self::time_series_index_collection_prefix(relation_id),
                Self::fulltext_index_collection_prefix(relation_id),
                Self::normalized_vector_collection_prefix(relation_id),
                Self::vector_index_state_prefix(relation_id),
                Self::column_batch_collection_prefix(relation_id),
                key_encoding::unique_index_reservation_prefix(collection),
            ]);
        }
        self.bytes_with_prefixes(collection, prefixes, controls)
    }

    /// The bytes of the keys and values of one index. The scan stops when `controls`
    /// interrupt the request.
    ///
    /// # Errors
    /// Returns an error for a failed read or an interrupted request.
    pub fn index_size(
        &self,
        collection: &str,
        name: &str,
        controls: Option<&StorageRequestContext<'_>>,
    ) -> Result<u64, CassieError> {
        let Some(index) = self.get_index(collection, name)? else {
            return Ok(0);
        };
        let prefixes = self.index_prefixes(&index)?;
        self.bytes_with_prefixes(&index.collection, prefixes, controls)
    }

    fn index_prefixes(&self, index: &IndexMeta) -> Result<Vec<Vec<u8>>, CassieError> {
        if index.kind == IndexKind::Vector {
            let prefix =
                self.normalized_vector_prefix_for_diagnostics(&index.collection, &index.field)?;
            return Ok(vec![prefix]);
        }
        let (Some(relation_id), Some(index_id)) = (index.relation_id(), index.storage_id()) else {
            return Ok(Vec::new());
        };
        Ok(match index.kind {
            IndexKind::Scalar => vec![
                Self::scalar_index_data_prefix(relation_id, index_id),
                Self::unique_scalar_index_reservation_prefix(&index.collection, &index.name),
            ],
            IndexKind::Column => vec![Self::column_batch_index_prefix(relation_id, index_id)],
            IndexKind::FullText => {
                vec![Self::fulltext_index_artifact_prefix(relation_id, index_id)]
            }
            IndexKind::TimeSeries => vec![key_encoding::time_series_index_artifact_prefix(
                relation_id,
                index_id,
            )],
            IndexKind::Vector | IndexKind::Hybrid => Vec::new(),
        })
    }

    fn bytes_with_prefixes(
        &self,
        collection: &str,
        prefixes: Vec<Vec<u8>>,
        controls: Option<&StorageRequestContext<'_>>,
    ) -> Result<u64, CassieError> {
        let tx = self.begin_data_readonly_tx_for(collection)?;
        let mut bytes = 0_u64;
        for prefix in prefixes {
            for entry in tx.scan(&Query::new().prefix(prefix.into()))? {
                if let Some(controls) = controls {
                    controls.check_interruption()?;
                }
                let (key, value) = entry?;
                let entry_bytes = key.len().saturating_add(value.len());
                bytes = bytes.saturating_add(u64::try_from(entry_bytes).unwrap_or(u64::MAX));
            }
        }
        Ok(bytes)
    }
}
