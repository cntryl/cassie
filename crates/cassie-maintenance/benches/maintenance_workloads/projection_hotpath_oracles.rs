use cassie_maintenance::projections::identity::{definition_fingerprint, deterministic_row_id};
use cassie_maintenance::projections::manifest::{hash_metadata_matches, ExpectedHashMetadata};
use serde_json::{json, Value};

const HASH_METADATA: ExpectedHashMetadata<'_> = ExpectedHashMetadata {
    algorithm: "sha256",
    digest_length: 32,
    canonical_encoder_version: 1,
    row_hash_version: 2,
    range_hash_version: 3,
    root_hash_version: 4,
};

pub fn manifests() -> [(Value, bool, &'static str); 4] {
    [
        (
            json!({"algorithm": "sha256", "digest_length": 32, "canonical_encoder_version": "1",
                "row_hash_version": "2", "range_hash_version": 3, "root_hash_version": 4}),
            true,
            "compatible",
        ),
        (
            json!({"algorithm": "sha256", "digest_length": 32, "canonical_encoder_version": 1,
                "row_hash_version": 2, "range_hash_version": 3, "root_hash_version": "4"}),
            true,
            "compatible",
        ),
        (
            json!({"algorithm": "sha256", "digest_length": 32, "canonical_encoder_version": 1,
                "row_hash_version": 2, "range_hash_version": 3}),
            false,
            "incompatible-missing-root_hash_version",
        ),
        (
            json!({"algorithm": "sha256", "digest_length": "032", "canonical_encoder_version": false}),
            false,
            "incompatible-digest_length",
        ),
    ]
}

pub fn manifest_match(manifest: &Value) -> (bool, String) {
    let mut status = String::from("compatible");
    let matches = hash_metadata_matches(manifest, &HASH_METADATA, &mut status);
    (matches, status)
}

pub fn should_describe_only_the_first_manifest_mismatch(manifests: &[(Value, bool, &str)]) {
    // Arrange
    for (manifest, expected, status) in manifests {
        // Act
        let actual = manifest_match(manifest);
        // Assert
        assert_eq!(actual, (*expected, (*status).to_owned()));
    }
}

pub const QUERIES: [&str; 4] = [
    "SELECT Amount FROM orders",
    "select amount from ORDERS",
    "select total from orders",
    "select amount FROM sales",
];

pub fn rows() -> [Value; 4] {
    [
        json!({"amount": 8, "code": "a"}),
        json!({"amount": 8, "code": "a"}),
        json!({"amount": 9, "code": "a"}),
        json!({"amount": 8, "code": null}),
    ]
}

pub fn should_preserve_projection_identity_case_payload_and_position(rows: &[Value; 4]) {
    // Arrange
    let first_position = 0;
    let second_position = 1;
    // Act
    let fingerprints = QUERIES.map(definition_fingerprint);
    let first = deterministic_row_id(first_position, &rows[0]);
    let second = deterministic_row_id(second_position, &rows[1]);
    let changed = deterministic_row_id(first_position, &rows[2]);
    // Assert
    assert_eq!(fingerprints[0], fingerprints[1]);
    assert_ne!(fingerprints[0], fingerprints[2]);
    assert_ne!(fingerprints[0], fingerprints[3]);
    assert_eq!(first.len(), 33);
    assert!(first.ends_with("-0000000000000000"));
    assert!(second.ends_with("-0000000000000001"));
    assert_eq!(&first[..16], &second[..16]);
    assert_ne!(&first[..16], &changed[..16]);
}
