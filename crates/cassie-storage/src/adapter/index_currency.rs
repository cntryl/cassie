//! Which indexes are current: a generation bump that touches no indexed value
//! stamps them with it, and startup names those it could not repair.

use super::{collect_scan, AdapterTransaction, CassieError, Midge, Query, RawStorageEntry};
use crate::catalog::IndexKind;

/// An index that startup could not repair within the memory of one repair.
/// No query uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnrepairedIndex {
    pub collection: String,
    /// The name that diagnostics report, `<kind>_repair:<index or column>`.
    pub artifact: String,
    pub reason: String,
}

impl UnrepairedIndex {
    /// Reports `error` for one index when a memory limit refused its repair.
    ///
    /// # Errors
    ///
    /// Returns every other error unchanged.
    pub(super) fn from_refusal(
        collection: &str,
        artifact: String,
        error: CassieError,
    ) -> Result<Self, CassieError> {
        let reason = match error {
            CassieError::ResourceLimit(reason) => reason,
            CassieError::Native(cntryl_midge::MidgeError::ResourceLimit(limit)) => {
                limit.to_string()
            }
            other => return Err(other),
        };
        Ok(Self {
            collection: collection.to_owned(),
            artifact,
            reason,
        })
    }
}

impl Midge {
    /// Raises the generation of `collection` for a change that leaves every
    /// indexed value as it was, such as adding, dropping or renaming a column.
    pub(super) fn advance_generation_keeping_indexes_in_tx(
        &self,
        tx: &mut AdapterTransaction,
        collection: &str,
        (current, next): (u64, u64),
    ) -> Result<(), CassieError> {
        for (key, value) in self.carried_index_states(tx, collection, (current, next))? {
            tx.put(key, value, None).map_err(CassieError::from)?;
        }
        tx.put(
            Self::collection_generation_key(collection),
            next.to_be_bytes().to_vec(),
            None,
        )
        .map_err(CassieError::from)
    }

    /// The writes that move each index of `collection` which is current at
    /// `previous` on to `next`. An index that was behind already stays behind.
    pub(super) fn carried_index_states(
        &self,
        tx: &AdapterTransaction,
        collection: &str,
        generations: (u64, u64),
    ) -> Result<Vec<RawStorageEntry>, CassieError> {
        let definitions = collect_scan(
            tx.scan(&Query::new().prefix(Self::index_collection_prefix(collection).into()))
                .map_err(CassieError::from)?,
        )?;
        let mut writes = Vec::new();
        for index in Self::decode_index_definitions(definitions)? {
            if index.collection != collection {
                continue;
            }
            match index.kind {
                IndexKind::FullText => {
                    writes.extend(Self::carried_fulltext_state(tx, &index, generations)?);
                }
                IndexKind::TimeSeries => {
                    writes.extend(Self::carried_time_series_manifest(tx, &index, generations)?);
                }
                _ => {}
            }
        }
        writes.extend(self.carried_vector_states(tx, collection, generations)?);
        Ok(writes)
    }
}
