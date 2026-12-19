//! Pure repair planning from a recorded projection integrity report.

use cassie_sql::ast::{ProjectionDiffTarget, ProjectionRepairScope, ProjectionVerificationMode};

use super::verification::VersionFacts;

/// The recorded integrity report facts a repair plan depends on.
#[derive(Debug, Clone, Copy)]
pub struct IntegrityFacts<'a> {
    /// Whether the report completed or recorded a verification mode.
    pub has_verification_record: bool,
    /// The verification mode string recorded by the report.
    pub mode: &'a str,
    /// The target collection recorded by the report.
    pub target: Option<&'a str>,
    /// The version recorded by the report.
    pub version_id: Option<&'a str>,
    /// The report state string.
    pub state: &'a str,
    /// Whether the report contains repairable findings.
    pub repairable: bool,
    /// Mismatch count from the report.
    pub mismatch_count: u64,
    /// Missing count from the report.
    pub missing_count: u64,
    /// Stale count from the report.
    pub stale_count: u64,
}

/// The catalog facts about a projection that a repair plan depends on.
#[derive(Debug, Clone, Copy)]
pub struct ProjectionFacts<'a> {
    /// The projection's collection name.
    pub collection: &'a str,
    /// Whether the projection is materialized.
    pub materialized: bool,
    /// The active version, when one is set.
    pub active_version: Option<&'a str>,
    /// All known versions.
    pub versions: &'a [VersionFacts<'a>],
    /// The materialized output collection, when recorded.
    pub materialized_output: Option<&'a str>,
}

/// A planned repair for one projection scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairPlan {
    /// The projection name.
    pub projection_name: String,
    /// The collection the repair writes.
    pub target_collection: String,
    /// The version being repaired, when one applies.
    pub version_id: Option<String>,
    /// The repair scope.
    pub scope: ProjectionRepairScope,
    /// The action label.
    pub action: String,
    /// Whether Cassie can execute this repair.
    pub executable: bool,
    /// Human-readable affected object summaries.
    pub affected_objects: Vec<String>,
    /// The source report state.
    pub source_report_state: String,
    /// Source mismatch count.
    pub source_mismatch_count: u64,
    /// Source missing count.
    pub source_missing_count: u64,
    /// Source stale count.
    pub source_stale_count: u64,
    /// The verification command that must follow the repair.
    pub verification_required: String,
    /// The post-verification state label.
    pub post_verification_state: String,
    /// The last error, when one is recorded.
    pub last_error: Option<String>,
}

/// Why a repair plan could not be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairPlanError {
    /// No verification report exists for the projection.
    VerificationRequired {
        /// The projection name.
        name: String,
    },
    /// Row or range repair was requested without repairable findings.
    NoRepairableFindings {
        /// The projection name.
        name: String,
    },
}

impl std::fmt::Display for RepairPlanError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::VerificationRequired { name } => write!(
                formatter,
                "repair planning for '{name}' requires a prior VERIFY PROJECTION report"
            ),
            Self::NoRepairableFindings { name } => write!(
                formatter,
                "latest integrity report for '{name}' has no repairable row or range findings"
            ),
        }
    }
}

/// Builds a repair plan for `scope` from the recorded integrity facts.
///
/// # Errors
///
/// Returns [`RepairPlanError::VerificationRequired`] when no verification report
/// exists, and [`RepairPlanError::NoRepairableFindings`] when a row or range
/// repair has nothing repairable.
pub fn build_repair_plan(
    projection: &ProjectionFacts<'_>,
    integrity: &IntegrityFacts<'_>,
    target: &ProjectionDiffTarget,
    scope: ProjectionRepairScope,
) -> Result<RepairPlan, RepairPlanError> {
    if !integrity.has_verification_record {
        return Err(RepairPlanError::VerificationRequired {
            name: target.name.clone(),
        });
    }
    let target_collection = integrity
        .target
        .map(str::to_string)
        .or_else(|| active_target_collection(projection, target.version_id.as_deref()))
        .unwrap_or_else(|| target.name.clone());
    let version_id = target
        .version_id
        .clone()
        .or_else(|| integrity.version_id.map(str::to_string));
    let executable = is_executable(projection, integrity, target, scope, version_id.as_deref());

    if matches!(
        scope,
        ProjectionRepairScope::Row | ProjectionRepairScope::Range
    ) && !integrity.repairable
    {
        return Err(RepairPlanError::NoRepairableFindings {
            name: target.name.clone(),
        });
    }

    Ok(RepairPlan {
        projection_name: target.name.clone(),
        target_collection,
        version_id,
        scope,
        action: action_for_scope(scope).to_string(),
        executable,
        affected_objects: vec![
            format!("mismatch_count={}", integrity.mismatch_count),
            format!("missing_count={}", integrity.missing_count),
            format!("stale_count={}", integrity.stale_count),
        ],
        source_report_state: integrity.state.to_string(),
        source_mismatch_count: integrity.mismatch_count,
        source_missing_count: integrity.missing_count,
        source_stale_count: integrity.stale_count,
        verification_required: verification_command(target),
        post_verification_state: "not_run".to_string(),
        last_error: None,
    })
}

fn is_executable(
    projection: &ProjectionFacts<'_>,
    integrity: &IntegrityFacts<'_>,
    target: &ProjectionDiffTarget,
    scope: ProjectionRepairScope,
    version_id: Option<&str>,
) -> bool {
    let full_mode = integrity.mode == ProjectionVerificationMode::Full.as_str();
    match scope {
        ProjectionRepairScope::Row | ProjectionRepairScope::Range => integrity.repairable,
        ProjectionRepairScope::Index => {
            integrity.repairable
                && integrity.mode == ProjectionVerificationMode::IndexesOnly.as_str()
        }
        ProjectionRepairScope::ProjectionVersion => version_id.is_some_and(|version_id| {
            projection.materialized
                && target.version_id.as_deref() == Some(version_id)
                && integrity.version_id == Some(version_id)
                && integrity.repairable
                && full_mode
                && projection.versions.iter().any(|version| {
                    version.version_id == version_id
                        && integrity.target == Some(version.output_collection)
                })
        }),
        ProjectionRepairScope::FullRebuild => {
            projection.materialized
                && integrity.repairable
                && full_mode
                && projection.active_version == version_id
        }
    }
}

fn active_target_collection(
    projection: &ProjectionFacts<'_>,
    requested_version: Option<&str>,
) -> Option<String> {
    if !projection.materialized {
        return Some(projection.collection.to_string());
    }
    let version_id = requested_version.or(projection.active_version);
    if let Some(version_id) = version_id {
        return projection
            .versions
            .iter()
            .find(|version| version.version_id == version_id)
            .map(|version| version.output_collection.to_string());
    }
    projection.materialized_output.map(str::to_string)
}

/// Returns the action label that repairs `scope`.
#[must_use]
pub const fn action_for_scope(scope: ProjectionRepairScope) -> &'static str {
    match scope {
        ProjectionRepairScope::Row | ProjectionRepairScope::Range => "rebuild_projection_hashes",
        ProjectionRepairScope::Index => "rebuild_index_entries",
        ProjectionRepairScope::ProjectionVersion => "refresh_projection_version",
        ProjectionRepairScope::FullRebuild => "refresh_materialized_projection",
    }
}

/// Returns the verification command that must run after a repair of `target`.
#[must_use]
pub fn verification_command(target: &ProjectionDiffTarget) -> String {
    if let Some(version_id) = target.version_id.as_ref() {
        format!(
            "VERIFY PROJECTION {} VERSION {} MODE full",
            target.name, version_id
        )
    } else {
        format!("VERIFY PROJECTION {} MODE full", target.name)
    }
}
