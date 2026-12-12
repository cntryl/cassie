use cassie_core::types::{DataType, FieldSchema, Schema};

use super::{
    encode_row, RowBlobField, RowBlobRecord, RowSchema, FORMAT_VERSION, MAGIC, TYPE_I64,
    TYPE_STRING,
};
use crate::StorageCodecError;

/// Builds a CRB1 frame from explicit directory entries `(field_id, type_tag, offset, len)`.
fn frame(present: &[u32], entries: &[(u32, u8, u32, u32)], payload: &[u8]) -> Vec<u8> {
    let max_field_id = present.iter().copied().max().unwrap_or_default();
    let bitmap_len = max_field_id.div_ceil(8);
    let mut presence = vec![0_u8; bitmap_len as usize];
    for id in present {
        presence[((id - 1) / 8) as usize] |= 1 << ((id - 1) % 8);
    }
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.push(FORMAT_VERSION);
    out.extend_from_slice(&1_u32.to_be_bytes());
    out.extend_from_slice(&max_field_id.to_be_bytes());
    out.extend_from_slice(&bitmap_len.to_be_bytes());
    out.extend_from_slice(&presence);
    out.extend_from_slice(&vec![0_u8; bitmap_len as usize]);
    out.extend_from_slice(&u32::try_from(entries.len()).expect("count").to_be_bytes());
    for (id, tag, offset, len) in entries {
        out.extend_from_slice(&id.to_be_bytes());
        out.push(*tag);
        out.extend_from_slice(&offset.to_be_bytes());
        out.extend_from_slice(&len.to_be_bytes());
    }
    out.extend_from_slice(payload);
    out
}

fn encoded(record: &RowBlobRecord<'_>, field_id: u32) -> (u8, Vec<u8>) {
    match record.field(field_id).expect("valid field") {
        Some(RowBlobField::Encoded { type_tag, bytes }) => (type_tag, bytes.to_vec()),
        other => panic!("expected encoded field {field_id}, got {other:?}"),
    }
}

fn integers(values: &[i64]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_be_bytes())
        .collect()
}

#[test]
fn should_read_every_field_of_an_encoded_row_by_id() {
    // Arrange
    let names = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"];
    let schema = RowSchema::from_schema(&Schema {
        fields: names
            .iter()
            .map(|name| FieldSchema {
                name: (*name).to_owned(),
                data_type: if *name == "j" {
                    DataType::Text
                } else {
                    DataType::Int
                },
                nullable: true,
            })
            .collect(),
    });
    let document = serde_json::json!({
        "a": 1, "b": -2, "c": 3, "d": 4, "e": 5, "f": 6, "g": 7, "h": 8, "i": 9, "j": "tail"
    });
    let row = encode_row(&schema, &document).expect("encode row");

    // Act
    let record = RowBlobRecord::parse(&row).expect("parse row");

    // Assert
    for (index, expected) in [1_i64, -2, 3, 4, 5, 6, 7, 8, 9].into_iter().enumerate() {
        let field_id = u32::try_from(index + 1).expect("field id");
        assert_eq!(
            encoded(&record, field_id),
            (TYPE_I64, expected.to_be_bytes().to_vec())
        );
    }
    assert_eq!(encoded(&record, 10), (TYPE_STRING, b"tail".to_vec()));
    assert!(record.field(11).expect("absent field").is_none());
}

#[test]
fn should_read_a_sparse_directory_with_skipped_field_ids() {
    // Arrange
    let payload = integers(&[10, 30]);
    let row = frame(
        &[1, 3],
        &[(1, TYPE_I64, 0, 8), (3, TYPE_I64, 8, 8)],
        &payload,
    );

    // Act
    let record = RowBlobRecord::parse(&row).expect("parse sparse row");

    // Assert
    assert_eq!(encoded(&record, 1).1, 10_i64.to_be_bytes());
    assert_eq!(encoded(&record, 3).1, 30_i64.to_be_bytes());
    assert!(record.field(2).expect("absent field").is_none());
}

#[test]
fn should_read_a_directory_whose_entries_are_not_in_field_order() {
    // Arrange
    let payload = integers(&[20, 10]);
    let row = frame(
        &[1, 2],
        &[(2, TYPE_I64, 0, 8), (1, TYPE_I64, 8, 8)],
        &payload,
    );

    // Act
    let record = RowBlobRecord::parse(&row).expect("parse reordered row");

    // Assert
    assert_eq!(encoded(&record, 1).1, 10_i64.to_be_bytes());
    assert_eq!(encoded(&record, 2).1, 20_i64.to_be_bytes());
}

#[test]
fn should_read_ranges_stored_out_of_payload_order() {
    // Arrange
    let payload = integers(&[20, 10]);
    let row = frame(
        &[1, 2],
        &[(1, TYPE_I64, 8, 8), (2, TYPE_I64, 0, 8)],
        &payload,
    );

    // Act
    let record = RowBlobRecord::parse(&row).expect("parse row with interleaved ranges");

    // Assert
    assert_eq!(encoded(&record, 1).1, 10_i64.to_be_bytes());
    assert_eq!(encoded(&record, 2).1, 20_i64.to_be_bytes());
}

#[test]
fn should_keep_the_last_entry_for_a_repeated_field_id() {
    // Arrange
    let payload = integers(&[7]);
    let row = frame(&[1], &[(1, TYPE_I64, 0, 0), (1, TYPE_I64, 0, 8)], &payload);

    // Act
    let record = RowBlobRecord::parse(&row).expect("parse repeated entry");

    // Assert
    assert_eq!(
        encoded(&record, 1),
        (TYPE_I64, 7_i64.to_be_bytes().to_vec())
    );
}

#[test]
fn should_reject_a_gap_between_field_ranges() {
    // Arrange
    let payload = vec![0_u8; 17];
    let row = frame(
        &[1, 2],
        &[(1, TYPE_I64, 0, 8), (2, TYPE_I64, 9, 8)],
        &payload,
    );

    // Act
    let parsed = RowBlobRecord::parse(&row);

    // Assert
    assert!(matches!(
        parsed,
        Err(StorageCodecError::InvalidEncoding(message))
            if message == "row blob field ranges must partition the payload"
    ));
}

#[test]
fn should_reject_trailing_payload_bytes() {
    // Arrange
    let payload = vec![0_u8; 9];
    let row = frame(&[1], &[(1, TYPE_I64, 0, 8)], &payload);

    // Act
    let parsed = RowBlobRecord::parse(&row);

    // Assert
    assert!(matches!(
        parsed,
        Err(StorageCodecError::InvalidEncoding(message))
            if message == "row blob contains trailing bytes"
    ));
}

#[test]
fn should_reject_a_field_range_past_the_payload() {
    // Arrange
    let payload = vec![0_u8; 8];
    let row = frame(&[1], &[(1, TYPE_I64, 0, 16)], &payload);

    // Act
    let parsed = RowBlobRecord::parse(&row);

    // Assert
    assert!(matches!(
        parsed,
        Err(StorageCodecError::InvalidEncoding(message))
            if message == "invalid row blob field bounds"
    ));
}

#[test]
fn should_reject_a_truncated_directory() {
    // Arrange
    let mut row = frame(&[1], &[(1, TYPE_I64, 0, 8)], &[]);
    row.truncate(row.len() - 3);

    // Act
    let parsed = RowBlobRecord::parse(&row);

    // Assert
    assert!(matches!(
        parsed,
        Err(StorageCodecError::InvalidEncoding(message)) if message == "truncated row blob"
    ));
}

#[test]
fn should_report_a_present_field_without_a_directory_entry() {
    // Arrange
    let payload = integers(&[10]);
    let row = frame(&[1, 2], &[(1, TYPE_I64, 0, 8)], &payload);
    let record = RowBlobRecord::parse(&row).expect("parse row");

    // Act
    let missing = record.field(2);

    // Assert
    assert!(matches!(
        missing,
        Err(StorageCodecError::InvalidEncoding(message))
            if message == "row blob field missing directory entry"
    ));
}
