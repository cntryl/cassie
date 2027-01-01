//! The stored form of a row hash.
//!
//! Every row write stores one, so it holds only what its key and the current
//! hash algorithm do not already say.

use super::{
    CassieError, Midge, RowHashRecord, StoredHashState, CANONICAL_ENCODER_VERSION,
    ROW_HASH_ALGORITHM, ROW_HASH_DIGEST_LENGTH, ROW_HASH_VERSION,
};

/// Names this layout together with the algorithm, digest length and versions
/// that [`decode`] fills in. Change it when any of them changes.
const FORMAT: u8 = 1;
const STORED_BYTES: usize = 34;

/// Each state at its [`state_code`].
const STATES: [StoredHashState; 6] = [
    StoredHashState::Current,
    StoredHashState::Stale,
    StoredHashState::Incomplete,
    StoredHashState::Incompatible,
    StoredHashState::Empty,
    StoredHashState::Tombstone,
];

const fn state_code(state: &StoredHashState) -> u8 {
    match state {
        StoredHashState::Current => 0,
        StoredHashState::Stale => 1,
        StoredHashState::Incomplete => 2,
        StoredHashState::Incompatible => 3,
        StoredHashState::Empty => 4,
        StoredHashState::Tombstone => 5,
    }
}

impl RowHashRecord {
    /// The storage key and value of this record.
    ///
    /// # Errors
    /// Returns an error when the digest is not a row digest.
    pub fn stored_entry(&self) -> Result<(Vec<u8>, Vec<u8>), CassieError> {
        let digest = u128::from_str_radix(&self.digest, 16)
            .map_err(|error| CassieError::Parse(format!("invalid row digest: {error}")))?;
        let mut value = Vec::with_capacity(STORED_BYTES);
        value.extend_from_slice(&[FORMAT, state_code(&self.state)]);
        value.extend_from_slice(&self.schema_epoch.to_be_bytes());
        value.extend_from_slice(&self.computed_ms.to_be_bytes());
        value.extend_from_slice(&digest.to_be_bytes());
        Ok((Midge::row_hash_key(&self.collection, &self.row_id), value))
    }
}

/// The row id in a row hash key of `collection`.
pub(super) fn row_id<'a>(collection: &str, key: &'a [u8]) -> Option<&'a str> {
    let id = key.strip_prefix(Midge::row_hash_prefix(collection).as_slice())?;
    std::str::from_utf8(id).ok()
}

/// The record stored for row `row_id` of `collection`, or `None` when `value`
/// is not one. Rows written before this layout hold the whole record as JSON
/// until their next write.
pub(super) fn decode(collection: &str, row_id: &str, value: &[u8]) -> Option<RowHashRecord> {
    if value.starts_with(b"{") {
        return serde_json::from_slice(value).ok();
    }
    let value: &[u8; STORED_BYTES] = value.try_into().ok()?;
    let [FORMAT, state, rest @ ..] = value else {
        return None;
    };
    let (schema_epoch, rest) = rest.split_first_chunk()?;
    let (computed_ms, digest) = rest.split_first_chunk()?;
    let digest = u128::from_be_bytes(digest.try_into().ok()?);
    Some(RowHashRecord {
        projection_id: collection.to_owned(),
        version_id: None,
        collection: collection.to_owned(),
        schema_epoch: u64::from_be_bytes(*schema_epoch),
        row_id: row_id.to_owned(),
        algorithm: ROW_HASH_ALGORITHM.to_owned(),
        digest_length: ROW_HASH_DIGEST_LENGTH,
        canonical_encoder_version: CANONICAL_ENCODER_VERSION,
        row_hash_version: ROW_HASH_VERSION,
        digest: format!("{digest:032x}"),
        state: STATES.get(usize::from(*state))?.clone(),
        computed_ms: u64::from_be_bytes(*computed_ms),
    })
}

#[cfg(test)]
mod tests {
    use super::{decode, row_id, RowHashRecord, STATES, STORED_BYTES};
    use crate::adapter::verification::compute_row_hash_record;
    use crate::adapter::RowSchema;
    use cassie_core::types::{DataType, FieldSchema, Schema};

    fn record() -> RowHashRecord {
        let table = "postgres.public.items";
        let schema = RowSchema::from_schema(&Schema { fields: Vec::new() });
        compute_row_hash_record(table, table, None, &schema, "one", &serde_json::json!({}))
    }

    /// Stored hashes must still match after an update. Refs #2776.
    #[test]
    fn should_keep_the_hash_of_a_character_column_without_a_length() {
        // Arrange
        let table = "postgres.public.items";
        let unbounded = DataType::Char { length: None };
        let schema = RowSchema::from_schema(&Schema {
            fields: [
                ("a", unbounded.clone()),
                ("b", DataType::Array(Box::new(unbounded))),
            ]
            .map(|(name, data_type)| FieldSchema {
                name: name.into(),
                data_type,
                nullable: true,
            })
            .to_vec(),
        });
        let row = serde_json::json!({"a": "x", "b": ["y"]});

        // Act
        let record = compute_row_hash_record(table, table, None, &schema, "one", &row);

        // Assert
        assert_eq!(record.digest, "6b8d790ca17753b06455dc76805ef7c1");
    }

    #[test]
    fn should_read_back_a_row_hash_in_every_state() {
        // Arrange
        let records = STATES.map(|state| RowHashRecord { state, ..record() });

        // Act
        let read = records.clone().map(|record| {
            let (key, value) = record.stored_entry().expect("entry");
            let id = row_id(&record.collection, &key)?.to_owned();
            decode(&record.collection, &id, &value)
        });

        // Assert
        assert_eq!(read, records.map(Some));
    }

    #[test]
    fn should_read_a_row_hash_stored_as_json() {
        // Arrange
        let expected = record();
        let stored = format!(
            concat!(
                r#"{{"projection_id":"postgres.public.items","version_id":null,"#,
                r#""collection":"postgres.public.items","schema_epoch":{},"row_id":"one","#,
                r#""algorithm":"cassie-fnv128","digest_length":16,"canonical_encoder_version":1,"#,
                r#""row_hash_version":1,"digest":"{}","state":"current","computed_ms":{}}}"#
            ),
            expected.schema_epoch, expected.digest, expected.computed_ms
        );

        // Act
        let read = decode("postgres.public.items", "one", stored.as_bytes());

        // Assert
        assert_eq!(read, Some(expected));
    }

    #[test]
    fn should_reject_a_value_that_is_not_a_row_hash() {
        // Arrange
        let (_, stored) = record().stored_entry().expect("entry");
        let mut other_format = stored.clone();
        other_format[0] += 1;
        let mut unknown_state = stored.clone();
        unknown_state[1] = u8::MAX;
        let values = [
            Vec::new(),
            stored[..STORED_BYTES - 1].to_vec(),
            other_format,
            unknown_state,
        ];

        // Act
        let read = values.map(|value| decode("postgres.public.items", "one", &value));

        // Assert
        assert_eq!(read, [None, None, None, None]);
    }
}
