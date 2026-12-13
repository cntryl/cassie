//! Shared descriptor decodes are keyed by the exact stored bytes.

use std::sync::Arc;

use super::{decode_shared, SHARED_DECODE_MAX_BYTES};

#[derive(Debug, PartialEq, Eq, serde::Deserialize)]
struct Descriptor {
    relation_id: u64,
    fields: Vec<String>,
}

#[test]
fn should_share_one_decode_for_identical_descriptor_bytes() {
    // Arrange
    let raw = br#"{"relation_id":7101,"fields":["id","name"]}"#;

    // Act
    let first = decode_shared::<Descriptor>(raw, None, "descriptor").ok();
    let second = decode_shared::<Descriptor>(raw, None, "descriptor").ok();

    // Assert
    let (first, second) = (first.expect("decode"), second.expect("decode"));
    assert!(Arc::ptr_eq(&first.value, &second.value));
    assert_eq!(first.value.relation_id, 7101);
}

#[test]
fn should_decode_changed_descriptor_bytes_afresh() {
    // Arrange
    let before = br#"{"relation_id":7102,"fields":["id"]}"#;
    let after = br#"{"relation_id":7102,"fields":["id","added"]}"#;

    // Act
    let old = decode_shared::<Descriptor>(before, None, "descriptor").ok();
    let new = decode_shared::<Descriptor>(after, None, "descriptor").ok();

    // Assert
    assert_eq!(old.expect("decode").value.fields, ["id"]);
    assert_eq!(new.expect("decode").value.fields, ["id", "added"]);
}

#[test]
fn should_keep_types_apart_for_identical_bytes() {
    // Arrange
    let raw = br#"{"relation_id":7103,"fields":[]}"#;

    // Act
    let descriptor = decode_shared::<Descriptor>(raw, None, "descriptor").ok();
    let value = decode_shared::<serde_json::Value>(raw, None, "value").ok();

    // Assert
    assert_eq!(descriptor.expect("decode").value.relation_id, 7103);
    assert_eq!(value.expect("decode").value["relation_id"], 7103);
}

#[test]
fn should_reject_invalid_descriptor_bytes_every_time() {
    // Arrange
    let raw = br#"{"relation_id":"not a number"}"#;

    // Act
    let first = decode_shared::<Descriptor>(raw, None, "descriptor").is_err();
    let second = decode_shared::<Descriptor>(raw, None, "descriptor").is_err();

    // Assert
    assert!(first && second);
}

#[test]
fn should_decode_oversized_descriptor_without_retaining_it() {
    // Arrange
    let padding = "x".repeat(SHARED_DECODE_MAX_BYTES);
    let raw = format!(r#"{{"relation_id":7104,"fields":["{padding}"]}}"#);

    // Act
    let first = decode_shared::<Descriptor>(raw.as_bytes(), None, "descriptor").ok();
    let second = decode_shared::<Descriptor>(raw.as_bytes(), None, "descriptor").ok();

    // Assert
    let (first, second) = (first.expect("decode"), second.expect("decode"));
    assert_eq!(first.value, second.value);
    assert!(!Arc::ptr_eq(&first.value, &second.value));
}
