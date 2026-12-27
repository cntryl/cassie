//! Optional bounded row-change proof on the existing column debt marker.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::{AdapterTransaction, CassieError, MaintenanceDebt, Midge, COLUMN_BATCH_ARTIFACT};
use crate::adapter::transactions::ExpectedStorageValue;
use crate::row_blob::RowSchema;

const PROOF_VERSION: u8 = 1;
const MAX_CHANGED_ROWS: usize = 256;
const MAX_DEBT_BYTES: usize = 64 * 1024;

#[derive(Deserialize, Serialize)]
struct ColumnDebt {
    #[serde(flatten)]
    common: MaintenanceDebt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    column_changes: Option<ColumnChanges>,
}

impl ColumnDebt {
    fn encode(mut self) -> Result<Vec<u8>, CassieError> {
        let encoded =
            serde_json::to_vec(&self).map_err(|error| CassieError::Parse(error.to_string()))?;
        if encoded.len() > MAX_DEBT_BYTES && self.column_changes.take().is_some() {
            return serde_json::to_vec(&self)
                .map_err(|error| CassieError::Parse(error.to_string()));
        }
        Ok(encoded)
    }
}

#[derive(Deserialize, Serialize)]
pub(in crate::adapter) struct ColumnChanges {
    version: u8,
    relation_id: u64,
    schema_version: u32,
    pub(in crate::adapter) base_generation: u64,
    pub(in crate::adapter) ids: Vec<String>,
}

impl ColumnChanges {
    pub(in crate::adapter) fn from_debt(
        raw: &[u8],
        collection: &str,
        generation: u64,
        schema: &RowSchema,
    ) -> Option<Self> {
        if raw.len() > MAX_DEBT_BYTES {
            return None;
        }
        let debt: ColumnDebt = serde_json::from_slice(raw).ok()?;
        let changes = debt.column_changes?;
        (debt.common.collection == collection
            && debt.common.artifact == COLUMN_BATCH_ARTIFACT
            && debt.common.target_generation == generation
            && changes.version == PROOF_VERSION
            && changes.relation_id == schema.relation_id
            && changes.schema_version == schema.schema_version
            && changes.base_generation < generation
            && !changes.ids.is_empty()
            && changes.ids.len() <= MAX_CHANGED_ROWS
            && changes.ids.windows(2).all(|pair| pair[0] < pair[1]))
        .then_some(changes)
    }

    fn extend(
        schema: &RowSchema,
        previous: Option<Self>,
        generation: u64,
        new_ids: &[String],
    ) -> Option<Self> {
        if new_ids.is_empty() || schema.relation_id == 0 {
            return None;
        }
        let base_generation = previous
            .as_ref()
            .map_or(generation.checked_sub(1)?, |previous| {
                previous.base_generation
            });
        let mut ids = BTreeSet::new();
        let mut bytes = 0usize;
        let old_ids = previous
            .as_ref()
            .map_or(&[][..], |previous| previous.ids.as_slice());
        for id in old_ids.iter().chain(new_ids) {
            if ids.insert(id.as_str()) {
                bytes = bytes.checked_add(id.len())?;
                if ids.len() > MAX_CHANGED_ROWS || bytes > MAX_DEBT_BYTES {
                    return None;
                }
            }
        }
        Some(Self {
            version: PROOF_VERSION,
            relation_id: schema.relation_id,
            schema_version: schema.schema_version,
            base_generation,
            ids: ids.into_iter().map(str::to_owned).collect(),
        })
    }
}

impl Midge {
    pub(super) fn record_column_row_changes_in_tx(
        tx: &mut AdapterTransaction,
        collection: &str,
        generation: u64,
        changed_ids: &[String],
    ) -> Result<(), CassieError> {
        let key = Self::maintenance_debt_key(collection, COLUMN_BATCH_ARTIFACT);
        let previous = tx.get(&key).map_err(CassieError::from)?;
        let schema = Self::row_schema_from_descriptor_tx(tx, collection)?;
        let column_changes = match previous.as_deref() {
            Some(raw) => generation
                .checked_sub(1)
                .and_then(|prior| ColumnChanges::from_debt(raw, collection, prior, &schema))
                .and_then(|prior| {
                    ColumnChanges::extend(&schema, Some(prior), generation, changed_ids)
                }),
            None => ColumnChanges::extend(&schema, None, generation, changed_ids),
        };
        let encoded = ColumnDebt {
            common: MaintenanceDebt::new(collection, COLUMN_BATCH_ARTIFACT, generation),
            column_changes,
        }
        .encode()?;
        if tx.publishes_natively() {
            let expected = previous.map_or(ExpectedStorageValue::Missing, |raw| {
                ExpectedStorageValue::Present(raw.to_vec())
            });
            tx.assert_expected_value(key.clone(), &expected)
                .map_err(CassieError::from)?;
        }
        tx.put(key, encoded, None).map_err(CassieError::from)
    }
}

pub(super) fn encode_failure(
    common: MaintenanceDebt,
    previous: Option<&[u8]>,
) -> Result<Option<Vec<u8>>, CassieError> {
    let column_changes = previous
        .filter(|raw| raw.len() <= MAX_DEBT_BYTES)
        .and_then(|raw| {
            let previous: ColumnDebt = serde_json::from_slice(raw).ok()?;
            (previous.common.collection == common.collection
                && previous.common.artifact == common.artifact
                && previous.common.target_generation == common.target_generation)
                .then_some(previous.column_changes)
                .flatten()
        });
    ColumnDebt {
        common,
        column_changes,
    }
    .encode()
    .map(Some)
}

#[cfg(test)]
mod tests {
    use super::{
        encode_failure, ColumnChanges, ColumnDebt, MaintenanceDebt, COLUMN_BATCH_ARTIFACT,
        MAX_DEBT_BYTES, PROOF_VERSION,
    };

    /// Refs #2050.
    #[test]
    fn should_drop_column_proof_when_failure_metadata_exceeds_the_encoded_cap() {
        // Arrange
        let mut marker = ColumnDebt {
            common: MaintenanceDebt::new("postgres.public.items", COLUMN_BATCH_ARTIFACT, 2),
            column_changes: Some(ColumnChanges {
                version: PROOF_VERSION,
                relation_id: 42,
                schema_version: 1,
                base_generation: 1,
                ids: vec![String::new()],
            }),
        };
        let framing_bytes = serde_json::to_vec(&marker).unwrap().len();
        marker.column_changes.as_mut().unwrap().ids[0] = "a".repeat(MAX_DEBT_BYTES - framing_bytes);
        let prior = serde_json::to_vec(&marker).unwrap();
        assert_eq!(prior.len(), MAX_DEBT_BYTES);
        marker.common.retry_count = 1;
        marker.common.last_error =
            Some("column_batch maintenance failed (details redacted)".into());

        // Act
        let encoded = encode_failure(marker.common, Some(&prior))
            .unwrap()
            .unwrap();
        let saved: ColumnDebt = serde_json::from_slice(&encoded).unwrap();

        // Assert
        assert!(encoded.len() <= MAX_DEBT_BYTES);
        assert!(saved.column_changes.is_none());
        assert_eq!(saved.common.target_generation, 2);
        assert_eq!(saved.common.retry_count, 1);
        assert!(saved.common.last_error.is_some());
    }
}
