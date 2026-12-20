use cassie_maintenance::projections::{
    repair_plan::{
        build_repair_plan, IntegrityFacts, ProjectionFacts, RepairPlan, RepairPlanError,
    },
    verification::{
        mode_components, resolve_verification_target, ProjectionFacts as VerificationFacts,
        VerificationTarget, VerificationTargetError, VersionFacts,
    },
};
use cassie_sql::ast::{ProjectionDiffTarget, ProjectionRepairScope, ProjectionVerificationMode};

pub const VARIANTS: usize = 4;
const NAME: &str = "activity_projection";
const MISSING: &str = "absent";

pub fn version_names(count: usize) -> Vec<(String, String)> {
    (0..count)
        .map(|index| (format!("v{index}"), format!("activity_v{index}")))
        .collect()
}

pub fn versions(names: &[(String, String)]) -> Vec<VersionFacts<'_>> {
    names
        .iter()
        .map(|(version, output)| VersionFacts {
            version_id: version,
            output_collection: output,
        })
        .collect()
}

pub struct Decision<'a> {
    projection: ProjectionFacts<'a>,
    integrity: IntegrityFacts<'a>,
    target: ProjectionDiffTarget,
    scope: ProjectionRepairScope,
}

pub struct Outcome {
    pub verification: Result<VerificationTarget, VerificationTargetError>,
    pub repair: Result<RepairPlan, RepairPlanError>,
}

pub fn decisions<'a>(versions: &'a [VersionFacts<'a>]) -> [Decision<'a>; VARIANTS] {
    let active = versions.last().expect("active version");
    let oldest = versions.first().expect("oldest version");
    let projection = ProjectionFacts {
        collection: NAME,
        materialized: true,
        active_version: Some(active.version_id),
        versions,
        materialized_output: None,
    };
    let integrity = IntegrityFacts {
        has_verification_record: true,
        mode: "full",
        target: Some(active.output_collection),
        version_id: Some(active.version_id),
        state: "mismatch",
        repairable: true,
        mismatch_count: 3,
        missing_count: 2,
        stale_count: 1,
    };
    let target = |version_id: Option<&str>| ProjectionDiffTarget {
        name: NAME.to_owned(),
        version_id: version_id.map(str::to_owned),
    };
    [
        Decision {
            projection,
            integrity: IntegrityFacts {
                target: None,
                ..integrity
            },
            target: target(None),
            scope: ProjectionRepairScope::FullRebuild,
        },
        Decision {
            projection,
            integrity: IntegrityFacts {
                version_id: Some(oldest.version_id),
                target: Some(oldest.output_collection),
                ..integrity
            },
            target: target(Some(oldest.version_id)),
            scope: ProjectionRepairScope::ProjectionVersion,
        },
        Decision {
            projection,
            integrity: IntegrityFacts {
                has_verification_record: false,
                ..integrity
            },
            target: target(Some(MISSING)),
            scope: ProjectionRepairScope::Range,
        },
        Decision {
            projection,
            integrity: IntegrityFacts {
                repairable: false,
                ..integrity
            },
            target: target(None),
            scope: ProjectionRepairScope::Row,
        },
    ]
}

impl Decision<'_> {
    pub fn evaluate(&self) -> Outcome {
        let facts = VerificationFacts {
            collection: self.projection.collection,
            active_version: self.projection.active_version,
            versions: self.projection.versions,
            materialized_output: self.projection.materialized_output,
        };
        Outcome {
            verification: resolve_verification_target(
                NAME,
                self.target.version_id.as_deref(),
                Some(facts),
                || panic!("an existing projection never needs an external existence lookup"),
            ),
            repair: build_repair_plan(&self.projection, &self.integrity, &self.target, self.scope),
        }
    }
}

pub fn should_route_active_explicit_and_missing_versions_to_exact_repairs(
    decisions: &[Decision<'_>; VARIANTS],
    versions: &[VersionFacts<'_>],
) {
    // Arrange
    let active = versions.last().expect("active version");
    let oldest = versions.first().expect("oldest version");
    // Act
    let [active_result, explicit_result, missing_result, clean_result] =
        decisions.each_ref().map(Decision::evaluate);
    // Assert
    for (result, version, action, command, scope) in [
        (
            active_result,
            active,
            "refresh_materialized_projection",
            format!("VERIFY PROJECTION {NAME} MODE full"),
            ProjectionRepairScope::FullRebuild,
        ),
        (
            explicit_result,
            oldest,
            "refresh_projection_version",
            format!(
                "VERIFY PROJECTION {NAME} VERSION {} MODE full",
                oldest.version_id
            ),
            ProjectionRepairScope::ProjectionVersion,
        ),
    ] {
        assert_eq!(
            result.verification.expect("target"),
            VerificationTarget {
                metadata_key: NAME.to_owned(),
                output_collection: version.output_collection.to_owned(),
                version_id: Some(version.version_id.to_owned()),
            }
        );
        assert_eq!(
            result.repair.expect("repair"),
            RepairPlan {
                projection_name: NAME.to_owned(),
                target_collection: version.output_collection.to_owned(),
                version_id: Some(version.version_id.to_owned()),
                scope,
                action: action.to_owned(),
                executable: true,
                affected_objects: vec![
                    "mismatch_count=3".to_owned(),
                    "missing_count=2".to_owned(),
                    "stale_count=1".to_owned()
                ],
                source_report_state: "mismatch".to_owned(),
                source_mismatch_count: 3,
                source_missing_count: 2,
                source_stale_count: 1,
                verification_required: command,
                post_verification_state: "not_run".to_owned(),
                last_error: None,
            }
        );
    }
    assert_eq!(
        missing_result.verification.unwrap_err(),
        VerificationTargetError::VersionMissing {
            version_id: MISSING.to_owned()
        }
    );
    assert_eq!(
        missing_result.repair.unwrap_err(),
        RepairPlanError::VerificationRequired {
            name: NAME.to_owned()
        }
    );
    assert_eq!(
        clean_result
            .verification
            .expect("active target")
            .version_id
            .as_deref(),
        Some(active.version_id)
    );
    assert_eq!(
        clean_result.repair.unwrap_err(),
        RepairPlanError::NoRepairableFindings {
            name: NAME.to_owned()
        }
    );
}

pub fn should_preserve_verification_mode_components_and_plain_collection_fallback() {
    // Arrange
    let modes = [
        ProjectionVerificationMode::MetadataOnly,
        ProjectionVerificationMode::HashesOnly,
        ProjectionVerificationMode::IndexesOnly,
        ProjectionVerificationMode::Full,
    ];
    // Act
    let components = modes.map(mode_components);
    let plain = resolve_verification_target("events", None, None, || true);
    let missing = resolve_verification_target("missing", None, None, || false);
    // Assert
    assert_eq!(
        components,
        [
            (true, false, false),
            (false, true, false),
            (false, false, true),
            (true, true, true)
        ]
    );
    assert_eq!(
        plain.expect("existing collection"),
        VerificationTarget {
            metadata_key: "events".to_owned(),
            output_collection: "events".to_owned(),
            version_id: None,
        }
    );
    assert_eq!(
        missing.expect_err("unknown collection"),
        VerificationTargetError::NotFound {
            name: "missing".to_owned()
        }
    );
}
