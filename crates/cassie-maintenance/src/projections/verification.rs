//! Verification target resolution and verification-mode component selection.

use cassie_sql::ast::ProjectionVerificationMode;

/// A known version of a materialized projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VersionFacts<'a> {
    /// The version identifier.
    pub version_id: &'a str,
    /// The collection that stores this version's output.
    pub output_collection: &'a str,
}

/// The catalog facts about a materialized projection needed to resolve a verification target.
#[derive(Debug, Clone, Copy)]
pub struct ProjectionFacts<'a> {
    /// The metadata key (the projection's collection name).
    pub collection: &'a str,
    /// The active version, when one is set.
    pub active_version: Option<&'a str>,
    /// All known versions of the projection.
    pub versions: &'a [VersionFacts<'a>],
    /// The materialized output collection, when recorded.
    pub materialized_output: Option<&'a str>,
}

/// A resolved verification target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationTarget {
    /// The key under which integrity metadata is recorded.
    pub metadata_key: String,
    /// The collection whose contents are verified.
    pub output_collection: String,
    /// The version being verified, when one applies.
    pub version_id: Option<String>,
}

/// Why a verification target could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerificationTargetError {
    /// The requested version is not registered on the projection.
    VersionMissing {
        /// The requested version identifier.
        version_id: String,
    },
    /// The materialized projection records no output collection.
    OutputCollectionMissing {
        /// The projection name.
        name: String,
    },
    /// Neither a projection nor a collection exists under the name.
    NotFound {
        /// The requested name.
        name: String,
    },
}

impl std::fmt::Display for VerificationTargetError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::VersionMissing { version_id } => {
                write!(
                    formatter,
                    "projection version '{version_id}' does not exist"
                )
            }
            Self::OutputCollectionMissing { name } => write!(
                formatter,
                "materialized projection '{name}' is missing output collection"
            ),
            Self::NotFound { name } => {
                write!(
                    formatter,
                    "projection or collection '{name}' does not exist"
                )
            }
        }
    }
}

/// Resolves the verification target for `name`.
///
/// When `projection` is present, the requested version (or the active version)
/// selects the output collection. Otherwise `exists` is consulted lazily to
/// decide whether `name` names a plain collection.
///
/// # Errors
///
/// Returns [`VerificationTargetError`] when the version is unknown, the
/// projection lacks an output collection, or the name does not exist.
pub fn resolve_verification_target(
    name: &str,
    requested_version: Option<&str>,
    projection: Option<ProjectionFacts<'_>>,
    exists: impl FnOnce() -> bool,
) -> Result<VerificationTarget, VerificationTargetError> {
    if let Some(projection) = projection {
        let version_id = requested_version
            .or(projection.active_version)
            .map(str::to_string);
        let output_collection = if let Some(version_id) = version_id.as_deref() {
            projection
                .versions
                .iter()
                .find(|version| version.version_id == version_id)
                .map(|version| version.output_collection.to_string())
                .ok_or_else(|| VerificationTargetError::VersionMissing {
                    version_id: version_id.to_string(),
                })?
        } else {
            projection
                .materialized_output
                .map(str::to_string)
                .ok_or_else(|| VerificationTargetError::OutputCollectionMissing {
                    name: name.to_string(),
                })?
        };
        return Ok(VerificationTarget {
            metadata_key: projection.collection.to_string(),
            output_collection,
            version_id,
        });
    }
    if !exists() {
        return Err(VerificationTargetError::NotFound {
            name: name.to_string(),
        });
    }
    Ok(VerificationTarget {
        metadata_key: name.to_string(),
        output_collection: name.to_string(),
        version_id: requested_version.map(str::to_string),
    })
}

/// Returns the `(metadata, hashes, indexes)` components checked by `mode`.
#[must_use]
pub const fn mode_components(mode: ProjectionVerificationMode) -> (bool, bool, bool) {
    match mode {
        ProjectionVerificationMode::MetadataOnly => (true, false, false),
        ProjectionVerificationMode::HashesOnly => (false, true, false),
        ProjectionVerificationMode::IndexesOnly => (false, false, true),
        ProjectionVerificationMode::Full => (true, true, true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VERSIONS: [VersionFacts<'static>; 1] = [VersionFacts {
        version_id: "v1",
        output_collection: "out_v1",
    }];

    #[test]
    fn should_resolve_active_version_output_for_projection() {
        // Arrange
        let projection = ProjectionFacts {
            collection: "orders_view",
            active_version: Some("v1"),
            versions: &VERSIONS,
            materialized_output: None,
        };

        // Act
        let target = resolve_verification_target("orders_view", None, Some(projection), || false)
            .expect("resolve target");

        // Assert
        assert_eq!(target.metadata_key, "orders_view");
        assert_eq!(target.output_collection, "out_v1");
        assert_eq!(target.version_id.as_deref(), Some("v1"));
    }

    #[test]
    fn should_reject_unknown_requested_version() {
        // Arrange
        let projection = ProjectionFacts {
            collection: "orders_view",
            active_version: None,
            versions: &VERSIONS,
            materialized_output: None,
        };

        // Act
        let error =
            resolve_verification_target("orders_view", Some("v9"), Some(projection), || false)
                .expect_err("unknown version");

        // Assert
        assert_eq!(error.to_string(), "projection version 'v9' does not exist");
    }

    #[test]
    fn should_not_consult_existence_when_projection_is_present() {
        // Arrange
        let projection = ProjectionFacts {
            collection: "orders_view",
            active_version: None,
            versions: &[],
            materialized_output: Some("out"),
        };
        let mut consulted = false;

        // Act
        let target = resolve_verification_target("orders_view", None, Some(projection), || {
            consulted = true;
            false
        })
        .expect("resolve target");

        // Assert
        assert!(!consulted);
        assert_eq!(target.output_collection, "out");
    }

    #[test]
    fn should_report_missing_collection_when_name_is_unknown() {
        // Arrange
        let exists = || false;

        // Act
        let error =
            resolve_verification_target("missing", None, None, exists).expect_err("missing name");

        // Assert
        assert_eq!(
            error.to_string(),
            "projection or collection 'missing' does not exist"
        );
    }

    #[test]
    fn should_select_components_for_each_mode() {
        // Arrange
        // Act
        // Assert
        assert_eq!(
            mode_components(ProjectionVerificationMode::MetadataOnly),
            (true, false, false)
        );
        assert_eq!(
            mode_components(ProjectionVerificationMode::HashesOnly),
            (false, true, false)
        );
        assert_eq!(
            mode_components(ProjectionVerificationMode::IndexesOnly),
            (false, false, true)
        );
        assert_eq!(
            mode_components(ProjectionVerificationMode::Full),
            (true, true, true)
        );
    }
}
