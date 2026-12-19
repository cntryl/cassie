//! Compatibility checks between a client-supplied projection manifest and stored hash metadata.

use serde_json::Value;

/// Hash metadata recorded for a stored projection root that a manifest must match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpectedHashMetadata<'a> {
    /// The digest algorithm name.
    pub algorithm: &'a str,
    /// The digest length in bytes.
    pub digest_length: u16,
    /// The canonical encoder version.
    pub canonical_encoder_version: u16,
    /// The row hash version.
    pub row_hash_version: u16,
    /// The range hash version.
    pub range_hash_version: u16,
    /// The root hash version.
    pub root_hash_version: u16,
}

/// Returns whether every compatibility field in `manifest` matches `expected`.
///
/// The first mismatching or missing field sets `compatibility_status` to
/// `incompatible-<field>` or `incompatible-missing-<field>`. Fields are checked
/// in order and checking stops at the first mismatch.
#[must_use]
pub fn hash_metadata_matches(
    manifest: &Value,
    expected: &ExpectedHashMetadata<'_>,
    compatibility_status: &mut String,
) -> bool {
    field_matches(manifest, "algorithm", expected.algorithm, compatibility_status)
        && field_matches(
            manifest,
            "digest_length",
            &expected.digest_length.to_string(),
            compatibility_status,
        )
        && field_matches(
            manifest,
            "canonical_encoder_version",
            &expected.canonical_encoder_version.to_string(),
            compatibility_status,
        )
        && field_matches(
            manifest,
            "row_hash_version",
            &expected.row_hash_version.to_string(),
            compatibility_status,
        )
        && field_matches(
            manifest,
            "range_hash_version",
            &expected.range_hash_version.to_string(),
            compatibility_status,
        )
        && field_matches(
            manifest,
            "root_hash_version",
            &expected.root_hash_version.to_string(),
            compatibility_status,
        )
}

fn field_matches(
    manifest: &Value,
    key: &str,
    expected: &str,
    compatibility_status: &mut String,
) -> bool {
    let Some(actual) = manifest.get(key) else {
        *compatibility_status = format!("incompatible-missing-{key}");
        return false;
    };
    let matches = actual.as_str().map_or_else(
        || {
            actual
                .as_u64()
                .is_some_and(|value| value.to_string() == expected)
        },
        |value| value == expected,
    );
    if !matches {
        *compatibility_status = format!("incompatible-{key}");
    }
    matches
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expected() -> ExpectedHashMetadata<'static> {
        ExpectedHashMetadata {
            algorithm: "sha256",
            digest_length: 32,
            canonical_encoder_version: 1,
            row_hash_version: 2,
            range_hash_version: 3,
            root_hash_version: 4,
        }
    }

    #[test]
    fn should_match_when_every_manifest_field_agrees() {
        // Arrange
        let manifest = serde_json::json!({
            "algorithm": "sha256",
            "digest_length": 32,
            "canonical_encoder_version": 1,
            "row_hash_version": "2",
            "range_hash_version": 3,
            "root_hash_version": 4,
        });
        let mut status = String::from("compatible");

        // Act
        let matches = hash_metadata_matches(&manifest, &expected(), &mut status);

        // Assert
        assert!(matches);
        assert_eq!(status, "compatible");
    }

    #[test]
    fn should_report_first_missing_field_in_compatibility_status() {
        // Arrange
        let manifest = serde_json::json!({ "algorithm": "sha256" });
        let mut status = String::new();

        // Act
        let matches = hash_metadata_matches(&manifest, &expected(), &mut status);

        // Assert
        assert!(!matches);
        assert_eq!(status, "incompatible-missing-digest_length");
    }

    #[test]
    fn should_report_mismatched_field_and_stop_checking() {
        // Arrange
        let manifest = serde_json::json!({
            "algorithm": "md5",
            "digest_length": 99,
        });
        let mut status = String::new();

        // Act
        let matches = hash_metadata_matches(&manifest, &expected(), &mut status);

        // Assert
        assert!(!matches);
        assert_eq!(status, "incompatible-algorithm");
    }
}
