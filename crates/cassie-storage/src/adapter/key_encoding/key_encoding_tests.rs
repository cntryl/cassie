#[cfg(test)]
use super::row_history::heap_row_relation;
use super::*;
use serde_json::json;

#[test]
fn should_build_deterministic_lexkey_storage_keys() {
    // Arrange
    let left = row_key(7, "id-1");

    // Act
    let right = row_key(7, "id-1");
    let other_family = row_hash_key("events", "id-1");

    // Assert
    assert_eq!(left, right);
    assert_ne!(left, other_family);
    assert!(!left.starts_with(b"__cassie__/"));
    assert!(!left.starts_with(b"r/"));
}

#[test]
fn should_build_prefix_that_matches_only_child_keys() {
    // Arrange
    let prefix = row_prefix(11);
    let matching = row_key(11, "1");
    let sibling = row_key(12, "1");

    // Act
    let decoded = utf8_suffix_after_prefix(&matching, &prefix);

    // Assert
    assert!(matching.starts_with(&prefix));
    assert!(!sibling.starts_with(&prefix));
    assert_eq!(decoded.as_deref(), Some("1"));
    assert!(!matching.windows(6).any(|window| window == b"orders"));
}

#[test]
fn should_distinguish_scoped_keys_given_database_schema_and_collection_names_containing_delimiters()
{
    // Arrange
    let name = r#"tenant."reporting.v2"."events.2026""#;

    // Act
    let database = database_key(name);
    let namespace = namespace_key(name);
    let collection = collection_schema_key(name);

    // Assert
    assert_ne!(database, namespace);
    assert_ne!(namespace, collection);
    assert_ne!(database, collection);
}

#[test]
fn should_preserve_key_scope_given_unicode_and_case_variants() {
    // Arrange
    let lowercase = collection_schema_key("tenant.public.cafe");
    let uppercase = collection_schema_key("tenant.public.\"CAFE\"");
    let unicode = collection_schema_key("tenant.public.café");

    // Act
    let distinct = lowercase != uppercase && lowercase != unicode && uppercase != unicode;

    // Assert
    assert!(distinct);
}

#[test]
fn should_not_cross_collection_boundaries_during_prefix_scans() {
    // Arrange
    let orders_prefix = index_collection_prefix("tenant.public.orders");
    let orders_key = index_key("tenant.public.orders", "created_at_idx");
    let archive_key = index_key("tenant.public.orders_archive", "created_at_idx");

    // Act
    let includes_child = orders_key.starts_with(&orders_prefix);
    let includes_sibling = archive_key.starts_with(&orders_prefix);

    // Assert
    assert!(includes_child);
    assert!(!includes_sibling);
}

#[test]
fn should_preserve_scalar_value_ordering() {
    // Arrange
    let values = vec![
        json!(null),
        json!(false),
        json!(true),
        json!(-10),
        json!(0),
        json!(7),
        json!(-1.25),
        json!(2.5),
        json!("a\u{0}a"),
        json!("aa"),
    ];

    // Act
    let encoded = values
        .iter()
        .map(|value| {
            let mut key = Vec::new();
            append_scalar_value(&mut key, value).expect("scalar value");
            key
        })
        .collect::<Vec<_>>();
    let mut sorted = encoded.clone();
    sorted.sort();

    // Assert
    assert_eq!(encoded, sorted);
}

#[test]
fn should_encode_json_composite_values_deterministically() {
    // Arrange
    let first = json!({"z": [true, {"n": 1, "b": 2}], "a": null});
    let reordered = json!({"a": null, "z": [true, {"b": 2, "n": 1}]});
    let array = json!([true, {"n": 1}]);
    let mut first_key = Vec::new();
    let mut reordered_key = Vec::new();
    let mut array_key = Vec::new();

    // Act
    let first_result = append_scalar_value(&mut first_key, &first);
    let reordered_result = append_scalar_value(&mut reordered_key, &reordered);
    let array_result = append_scalar_value(&mut array_key, &array);

    // Assert
    assert!(first_result.is_ok());
    assert!(reordered_result.is_ok());
    assert!(array_result.is_ok());
    assert_eq!(first_key, reordered_key);
    assert_ne!(first_key, array_key);
}

#[test]
fn should_include_embedded_nul_text_in_scalar_order() {
    // Arrange
    let before = scalar_index_entry_key(7, 9, &[json!("a\u{0}a")], "1").unwrap();
    let after = scalar_index_entry_key(7, 9, &[json!("aa")], "1").unwrap();

    // Act
    let is_ordered = before < after;

    // Assert
    assert!(is_ordered);
}

#[test]
fn should_use_compact_internal_markers_for_frequently_used_path_components() {
    // Arrange
    let collection = "events";
    let index = "email_idx";
    let key = scalar_index_data_prefix(7, 9);
    let ts = time_series_index_data_prefix(7, 9);
    let row = column_store_row_prefix(7);
    let metadata = column_batch_metadata_key(7, 9);
    let segment = column_batch_row_ids_key(7, 9, 1, 1);
    let reservation_constraint =
        unique_constraint_reservation_key(collection, "email", &json!("tenant")).unwrap();
    let reservation_index =
        unique_scalar_index_reservation_key(collection, index, &[json!(1)]).unwrap();

    // Act
    let scalar_parts = key
        .split(|byte| *byte == LexKey::SEPARATOR)
        .collect::<Vec<_>>();
    let ts_parts = ts
        .split(|byte| *byte == LexKey::SEPARATOR)
        .collect::<Vec<_>>();
    let row_parts = row
        .split(|byte| *byte == LexKey::SEPARATOR)
        .collect::<Vec<_>>();
    let metadata_parts = metadata
        .split(|byte| *byte == LexKey::SEPARATOR)
        .collect::<Vec<_>>();
    let segment_parts = segment
        .split(|byte| *byte == LexKey::SEPARATOR)
        .collect::<Vec<_>>();
    let reservation_constraint_parts = reservation_constraint
        .split(|byte| *byte == LexKey::SEPARATOR)
        .collect::<Vec<_>>();
    let reservation_index_parts = reservation_index
        .split(|byte| *byte == LexKey::SEPARATOR)
        .collect::<Vec<_>>();
    let fulltext_metadata = fulltext_index_key(7, 11);
    let fulltext_metadata_parts = fulltext_metadata
        .split(|byte| *byte == LexKey::SEPARATOR)
        .collect::<Vec<_>>();
    let fulltext_term_record = fulltext_term_record_key(7, 11, "alpha");
    let fulltext_term_record_parts = fulltext_term_record
        .split(|byte| *byte == LexKey::SEPARATOR)
        .collect::<Vec<_>>();
    let fulltext_terms = fulltext_term_postings_block_key(7, 11, "alpha", "doc-id-1");
    let fulltext_terms_parts = fulltext_terms
        .split(|byte| *byte == LexKey::SEPARATOR)
        .collect::<Vec<_>>();
    let fulltext_doc = fulltext_document_stats_key(7, 11, "doc-id-1");
    let fulltext_doc_parts = fulltext_doc
        .split(|byte| *byte == LexKey::SEPARATOR)
        .collect::<Vec<_>>();

    // Assert
    assert!(!scalar_parts.iter().any(|part| part == b"data"));
    assert!(!ts_parts.iter().any(|part| part == b"data"));
    assert!(!row_parts.iter().any(|part| part == b"row"));
    assert!(!row_parts.iter().any(|part| part == b"field"));
    assert!(!metadata_parts.iter().any(|part| part == b"metadata"));
    assert!(!segment_parts.iter().any(|part| part == b"segment"));
    assert!(!reservation_constraint_parts
        .iter()
        .any(|part| part == b"constraint"));
    assert!(!reservation_index_parts.iter().any(|part| part == b"index"));
    assert!(!fulltext_metadata_parts
        .iter()
        .any(|part| part == b"metadata"));
    assert!(fulltext_metadata_parts.contains(&FULLTEXT_ARTIFACT_META.as_slice()));
    assert!(!fulltext_term_record_parts
        .iter()
        .any(|part| part == b"term"));
    assert!(fulltext_term_record_parts.contains(&FULLTEXT_ARTIFACT_TERM.as_slice()));
    assert!(fulltext_terms_parts.contains(&FULLTEXT_ARTIFACT_POSTINGS.as_slice()));
    assert!(!fulltext_terms_parts.iter().any(|part| part == b"postings"));
    assert!(fulltext_doc_parts.contains(&FULLTEXT_ARTIFACT_DOCUMENT.as_slice()));
    assert!(!fulltext_doc_parts.iter().any(|part| part == b"documents"));
    assert_eq!(FULLTEXT_ARTIFACT_META.len(), 1);
    assert_eq!(FULLTEXT_ARTIFACT_TERM.len(), 1);
    assert_eq!(FULLTEXT_ARTIFACT_POSTINGS.len(), 1);
    assert_eq!(FULLTEXT_ARTIFACT_DOCUMENT.len(), 1);
}

#[test]
fn should_build_unique_reservation_prefixes_that_match_their_keys() {
    // Arrange
    let collection = "events";
    let constraint_prefix = unique_constraint_reservation_field_prefix(collection, "email");
    let index_prefix = unique_scalar_index_reservation_prefix(collection, "email_idx");
    let constraint_sibling =
        unique_constraint_reservation_key(collection, "email_archive", &json!("reuse@example.com"))
            .unwrap();
    let index_sibling = unique_scalar_index_reservation_key(
        collection,
        "email_archive_idx",
        &[json!("reuse@example.com")],
    )
    .unwrap();
    let values = [
        json!(null),
        json!(false),
        json!(1),
        json!(1.5),
        json!("reuse@example.com"),
    ];

    // Act
    let constraints_match = values.iter().all(|value| {
        unique_constraint_reservation_key(collection, "email", value)
            .is_ok_and(|key| key.starts_with(&constraint_prefix))
    });
    let indexes_match = values.iter().all(|value| {
        unique_scalar_index_reservation_key(collection, "email_idx", std::slice::from_ref(value))
            .is_ok_and(|key| key.starts_with(&index_prefix))
    });

    // Assert
    assert!(constraints_match);
    assert!(indexes_match);
    assert!(!constraint_sibling.starts_with(&constraint_prefix));
    assert!(!index_sibling.starts_with(&index_prefix));
}

#[test]
fn should_isolate_generated_unique_index_reservations_from_all_legacy_names() {
    // Arrange
    let collection = "events";
    let first = generated_unique_index_reservation_prefix(collection, 41);
    let second = generated_unique_index_reservation_prefix(collection, 42);
    let first_key = generated_unique_index_reservation_key(collection, 41, &[json!(1)]).unwrap();
    let second_key = generated_unique_index_reservation_key(collection, 42, &[json!(1)]).unwrap();
    let legacy_key = unique_scalar_index_reservation_key(collection, "41", &[json!(1)]).unwrap();
    let other_collection =
        generated_unique_index_reservation_key("other", 41, &[json!(1)]).unwrap();
    // Act
    let results = [
        first_key.starts_with(&first),
        second_key.starts_with(&second),
        !first_key.starts_with(&second),
        !legacy_key.starts_with(&first),
        !first_key.starts_with(&unique_index_reservation_prefix(collection)),
        !other_collection.starts_with(&first),
        first_key.starts_with(&generated_unique_index_reservations_prefix(collection)),
    ];

    // Assert
    assert!(results.iter().all(|isolated| *isolated));
}

#[test]
fn should_encode_time_series_bucket_bounds_as_ordered_integers() {
    // Arrange
    let before = time_series_index_entry_key(7, 9, "tenant", -1, -1, 0, "a");
    let middle = time_series_index_entry_key(7, 9, "tenant", 0, 0, 0, "a");
    let after = time_series_index_entry_key(7, 9, "tenant", 1, 1, 0, "a");
    let data_prefix = time_series_index_data_prefix(7, 9);

    // Act
    let ordered = before < middle && middle < after;

    // Assert
    assert!(ordered);
    assert!(middle.starts_with(&data_prefix));
    assert_eq!(
        decode_time_series_entry_key(&middle, &data_prefix),
        Some(("tenant".to_string(), 0, 0, 0, "a".to_string()))
    );
    assert!(!middle
        .windows(b"1970-01-01".len())
        .any(|window| window == b"1970-01-01"));
}

#[test]
fn should_round_trip_time_series_entry_string_components() {
    // Arrange
    let data_prefix = time_series_index_data_prefix(7, 9);
    let cases = [
        ("", ""),
        ("", "event"),
        ("tenant", ""),
        ("tenant", "event"),
        ("tenant\0west", "event\0id"),
    ];

    // Act
    let decoded = cases
        .iter()
        .map(|(partition, id)| {
            let key = time_series_index_entry_key(7, 9, partition, -7, 11, 13, id);
            decode_time_series_entry_key(&key, &data_prefix)
        })
        .collect::<Vec<_>>();

    // Assert
    let expected = cases
        .iter()
        .map(|(partition, id)| Some(((*partition).to_string(), -7, 11, 13, (*id).to_string())))
        .collect::<Vec<_>>();
    assert_eq!(decoded, expected);
}

#[test]
fn should_round_trip_time_series_bucket_count_partitions() {
    // Arrange
    let count_prefix = time_series_index_bucket_count_prefix(7, 9);
    let partitions = ["", "tenant", "tenant\0west"];

    // Act
    let decoded = partitions
        .iter()
        .map(|partition| {
            let key = time_series_index_bucket_count_key(7, 9, partition, -7);
            decode_time_series_bucket_count_key(&key, &count_prefix)
        })
        .collect::<Vec<_>>();

    // Assert
    let expected = partitions
        .iter()
        .map(|partition| Some(((*partition).to_string(), -7)))
        .collect::<Vec<_>>();
    assert_eq!(decoded, expected);
}

#[test]
fn should_agree_with_the_suffix_builder_on_row_id_visibility() {
    // Arrange
    let prefix = b"p/".as_slice();
    let keys: [&[u8]; 8] = [
        b"p/a",
        b"p/",
        b"q/a",
        b"p/a\x00b",
        b"p/\x00",
        b"p/\xff",
        b"p/a\x00\xc3",
        "p/\u{e9}t\u{e9}".as_bytes(),
    ];

    // Act
    let mismatches = keys
        .iter()
        .filter(|key| {
            let built = utf8_suffix_after_prefix(key, prefix).is_some_and(|id| !id.is_empty());
            built != has_utf8_suffix_after_prefix(key, prefix)
        })
        .count();

    // Assert
    assert_eq!(mismatches, 0);
}

#[test]
fn should_read_the_relation_of_heap_row_keys_only() {
    // Arrange
    let keys = [
        (row_key(7, "id-1"), Some(7)),
        (row_key(256, ""), Some(256)),
        (row_key(u64::MAX, "\0"), Some(u64::MAX)),
        (column_store_row_key(7, "id-1"), None),
        (doc_key("events", "id-1"), None),
        (row_prefix(7)[..4].to_vec(), None),
    ];

    // Act
    let relations = keys
        .iter()
        .map(|(key, _)| heap_row_relation(key))
        .collect::<Vec<_>>();

    // Assert
    let expected = keys
        .iter()
        .map(|(_, relation)| *relation)
        .collect::<Vec<_>>();
    assert_eq!(relations, expected);
}
