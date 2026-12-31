//! Hash-only extension of the existing maintenance marker.

use serde::{Deserialize, Serialize};

use super::{AdapterTransaction, CassieError, MaintenanceDebt, Midge, PROJECTION_HASH_ARTIFACT};
use crate::adapter::transactions::{ExpectedStorageValue, HashStageTransaction};
use crate::adapter::verification::HashDebtCleanup;

#[derive(Deserialize, Serialize)]
struct PendingHashDebt {
    #[serde(flatten)]
    debt: MaintenanceDebt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_row_delta: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    overlapping: bool,
}

impl PendingHashDebt {
    fn decode(raw: &[u8], collection: &str) -> Option<Self> {
        let marker = serde_json::from_slice::<Self>(raw).ok()?;
        (marker.debt.collection == collection && marker.debt.artifact == PROJECTION_HASH_ARTIFACT)
            .then_some(marker)
    }

    fn owned(raw: &[u8], collection: &str, generation: u64) -> Option<Self> {
        Self::decode(raw, collection).filter(|marker| marker.debt.target_generation == generation)
    }

    /// Whether earlier rows are missing in the published count, by a number
    /// that the marker does not state.
    fn is_uncounted(&self) -> bool {
        self.overlapping && self.pending_row_delta.is_none()
    }

    fn encode(&self) -> Result<Vec<u8>, CassieError> {
        serde_json::to_vec(self).map_err(|error| CassieError::Parse(error.to_string()))
    }
}

/// A marker that replaces the one of an unfinished write.
pub(super) fn encode_uncounted(collection: &str, generation: u64) -> Result<Vec<u8>, CassieError> {
    PendingHashDebt {
        debt: MaintenanceDebt::new(collection, PROJECTION_HASH_ARTIFACT, generation),
        pending_row_delta: None,
        overlapping: true,
    }
    .encode()
}

impl Midge {
    pub(super) fn has_uncounted_hash_rows(
        &self,
        collection: &str,
        generation: u64,
    ) -> Result<bool, CassieError> {
        let tx = self.begin_data_readonly_tx_for(collection)?;
        let debt = ObservedHashDebt::read(&tx, collection, generation)?;
        Ok(debt
            .and_then(|debt| debt.marker)
            .is_some_and(|marker| marker.is_uncounted()))
    }

    pub(super) fn record_buffered_hash_debt(
        tx: &mut AdapterTransaction,
        collection: &str,
        generation: u64,
        row_delta: Option<i64>,
    ) -> Result<bool, CassieError> {
        let key = Self::maintenance_debt_key(collection, PROJECTION_HASH_ARTIFACT);
        let previous = tx.get(&key).map_err(CassieError::from)?;
        let pending_row_delta = match previous.as_deref() {
            None => row_delta,
            Some(raw) => {
                let Some(marker) = PendingHashDebt::decode(raw, collection) else {
                    // An opaque marker still blocks reads. Fence it without
                    // replacing bytes that only recovery can interpret.
                    tx.assert_expected_value(key, &ExpectedStorageValue::Present(raw.to_vec()))
                        .map_err(CassieError::from)?;
                    return Ok(false);
                };
                marker
                    .pending_row_delta
                    .filter(|_| marker.debt.target_generation == generation.wrapping_sub(1))
                    .and_then(|delta| delta.checked_add(row_delta?))
            }
        };
        let marker = PendingHashDebt {
            debt: MaintenanceDebt::new(collection, PROJECTION_HASH_ARTIFACT, generation),
            pending_row_delta,
            overlapping: previous.is_some(),
        };
        tx.put(key, marker.encode()?, None)
            .map_err(CassieError::from)?;
        Ok(pending_row_delta.is_some())
    }
}

/// The exact marker seen before choosing the row limit. A malformed or
/// differently owned marker remains visible to recovery.
pub(in crate::adapter) struct ObservedHashDebt {
    pub(in crate::adapter) generation: u64,
    raw: Vec<u8>,
    marker: Option<PendingHashDebt>,
}

impl ObservedHashDebt {
    pub(in crate::adapter) fn read(
        tx: &AdapterTransaction,
        collection: &str,
        generation: u64,
    ) -> Result<Option<Self>, CassieError> {
        let key = Midge::maintenance_debt_key(collection, PROJECTION_HASH_ARTIFACT);
        let Some(raw) = tx.get(&key).map_err(CassieError::from)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            generation,
            marker: PendingHashDebt::owned(&raw, collection, generation),
            raw: raw.to_vec(),
        }))
    }

    pub(in crate::adapter) fn pending_delta(&self) -> Option<i64> {
        self.marker.as_ref()?.pending_row_delta
    }

    pub(in crate::adapter) fn is_ordinary(&self) -> bool {
        self.marker
            .as_ref()
            .is_some_and(|marker| !marker.overlapping)
    }

    pub(in crate::adapter) fn owned_bytes(&self) -> Option<&[u8]> {
        self.marker.as_ref().map(|_| self.raw.as_slice())
    }

    pub(in crate::adapter) fn stage(
        &self,
        tx: &mut HashStageTransaction,
        collection: &str,
        keep_stale_marker: bool,
        coalesce: bool,
    ) -> Result<HashDebtCleanup, CassieError> {
        let key = Midge::maintenance_debt_key(collection, PROJECTION_HASH_ARTIFACT);
        // Midge also checks the key's sequence, so an identical replacement conflicts.
        tx.assert_value(key.clone(), Some(self.raw.clone()))
            .map_err(CassieError::from)?;
        let Some(marker) = &self.marker else {
            return Ok(HashDebtCleanup::Unmatched);
        };
        if keep_stale_marker && (!coalesce || !marker.overlapping) {
            // A primary arriving before the separate clear starts from this
            // published count. Its own delta must not include the old one.
            let consumed = PendingHashDebt {
                debt: marker.debt.clone(),
                pending_row_delta: Some(0),
                overlapping: false,
            }
            .encode()?;
            tx.put(key, consumed.clone(), None)
                .map_err(CassieError::from)?;
            return Ok(HashDebtCleanup::Consumed(consumed));
        }
        tx.delete(key).map_err(CassieError::from)?;
        Ok(HashDebtCleanup::Staged)
    }
}

pub(super) fn encode_failure(
    debt: MaintenanceDebt,
    previous: Option<&[u8]>,
) -> Result<Option<Vec<u8>>, CassieError> {
    if debt.artifact == PROJECTION_HASH_ARTIFACT {
        if let Some(raw) = previous {
            let Some(mut marker) =
                PendingHashDebt::owned(raw, &debt.collection, debt.target_generation)
            else {
                return Ok(None);
            };
            marker.debt = debt;
            return marker.encode().map(Some);
        }
    }
    serde_json::to_vec(&debt)
        .map(Some)
        .map_err(|error| CassieError::Parse(error.to_string()))
}
