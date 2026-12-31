//! Verification report preparation shared by public VERIFY and private repair work.
use super::super::command_output::Cell;
use super::super::{check_timeout, command_output};
use super::{catalog, now_ms, persist_projection_metadata, Cassie, QueryError};
use crate::types::DataType;
use cassie_maintenance::projections::verification::{
    mode_components, resolve_verification_target as resolve_verification_target_facts,
    ProjectionFacts, VerificationTarget, VersionFacts,
};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::QueryResult;
use cassie_storage::adapter::{IntegrityCheckReport, QueryStorageRequest};

pub(crate) fn projection_verification_column_definitions() -> [(&'static str, DataType); 10] {
    [
        ("state", DataType::Text),
        ("target_collection", DataType::Text),
        ("mode", DataType::Text),
        ("mismatch_count", DataType::BigInt),
        ("missing_count", DataType::BigInt),
        ("stale_count", DataType::BigInt),
        ("repairable", DataType::Boolean),
        ("checked_components", DataType::Text),
        ("skipped_components", DataType::Text),
        ("last_error", DataType::Text),
    ]
}

pub(in crate::executor::execution) fn verify_projection(
    cassie: &Cassie,
    statement: &crate::sql::ast::VerifyProjectionStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let verification = prepare_verification(cassie, statement)?;
    let target = &verification.target;
    let report = &verification.report;
    let columns = projection_verification_column_definitions();
    let mut result = command_output::columns("VERIFY PROJECTION", &columns, controls)?;
    command_output::push_row(
        &mut result,
        &[
            Cell::Text(report.state.as_str()),
            Cell::Text(&target.output_collection),
            Cell::Text(statement.mode.as_str()),
            Cell::Int(u64_to_i64(report.mismatch_count)),
            Cell::Int(u64_to_i64(report.missing_count)),
            Cell::Int(u64_to_i64(report.stale_count)),
            Cell::Bool(report.repairable),
            Cell::Joined(&report.checked_components),
            Cell::Joined(&report.skipped_components),
            Cell::Text(report.last_error.as_deref().unwrap_or_default()),
        ],
        controls,
    )?;
    let output = result.finish()?;
    publish_verification(cassie, verification, controls)?;
    Ok(output)
}

pub(in crate::executor::execution) fn verify_projection_state(
    cassie: &Cassie,
    statement: &crate::sql::ast::VerifyProjectionStatement,
    controls: &QueryExecutionControls,
) -> Result<catalog::ProjectionVerificationState, QueryError> {
    let verification = prepare_verification(cassie, statement)?;
    check_timeout(controls)?;
    publish_verification(cassie, verification, controls)
}

struct Verification {
    target: VerificationTarget,
    report: IntegrityCheckReport,
    integrity: catalog::ProjectionIntegrityReportMeta,
}

fn prepare_verification(
    cassie: &Cassie,
    statement: &crate::sql::ast::VerifyProjectionStatement,
) -> Result<Verification, QueryError> {
    let target = resolve_verification_target(cassie, statement)?;
    let (metadata, hashes, indexes) = mode_components(statement.mode);
    let report = cassie
        .midge
        .verify_projection_integrity(&target.output_collection, hashes, indexes, metadata)
        .map_err(|error| QueryError::General(error.to_string()))?;
    let completed_ms = Some(now_ms());
    let persisted = catalog::ProjectionIntegrityReportMeta {
        state: report.state.clone(),
        target: Some(target.output_collection.clone()),
        version_id: target.version_id.clone(),
        mode: statement.mode.as_str().to_string(),
        checked_components: report.checked_components.clone(),
        skipped_components: report.skipped_components.clone(),
        mismatch_count: report.mismatch_count,
        missing_count: report.missing_count,
        stale_count: report.stale_count,
        repairable: report.repairable,
        elapsed_ms: report.elapsed_ms,
        completed_ms,
        last_error: report.last_error.clone(),
    };
    Ok(Verification {
        target,
        report,
        integrity: persisted,
    })
}

/// Adds the report to the metadata as it is stored now. The copy of the catalog
/// can be older, and would take back the row count of a later write.
fn publish_verification(
    cassie: &Cassie,
    verification: Verification,
    controls: &QueryExecutionControls,
) -> Result<catalog::ProjectionVerificationState, QueryError> {
    let Verification {
        target,
        report,
        integrity,
    } = verification;
    let key = cassie.midge.canonical_collection_name(&target.metadata_key);
    cassie.midge.with_transaction_write_gates(
        std::slice::from_ref(&key),
        false,
        &controls.storage_request(),
        || {
            let stored = cassie
                .midge
                .projection_metadata(&key)
                .map_err(QueryError::from)?;
            let mut projection = stored
                .or_else(|| cassie.catalog.get_projection_metadata(&target.metadata_key))
                .or_else(|| {
                    cassie
                        .catalog
                        .get_materialized_projection(&target.metadata_key)
                })
                .unwrap_or_else(|| catalog::ProjectionMeta::new(&target.metadata_key, 1));
            add_report(
                &mut projection,
                target.version_id.as_deref(),
                &report,
                integrity,
            );
            persist_projection_metadata(cassie, projection)
        },
    )?;
    cassie.runtime.record_projection_integrity_verification(
        target.metadata_key,
        report.state != catalog::ProjectionVerificationState::Verified,
    );
    Ok(report.state)
}

fn add_report(
    projection: &mut catalog::ProjectionMeta,
    version_id: Option<&str>,
    report: &IntegrityCheckReport,
    integrity: catalog::ProjectionIntegrityReportMeta,
) {
    let completed_ms = integrity.completed_ms;
    projection.integrity = integrity;
    let version = version_id.and_then(|version_id| {
        projection
            .versions
            .iter_mut()
            .find(|version| version.version_id == version_id)
    });
    if let Some(version) = version {
        let verification = &mut version.verification;
        verification.state = report.state.clone();
        verification.completed_ms = completed_ms;
        verification.mismatch_count = report
            .mismatch_count
            .saturating_add(report.missing_count)
            .saturating_add(report.stale_count);
        verification.unverifiable_ranges = report.missing_count.saturating_add(report.stale_count);
        verification.failure_reason.clone_from(&report.last_error);
    }
}

fn resolve_verification_target(
    cassie: &Cassie,
    statement: &crate::sql::ast::VerifyProjectionStatement,
) -> Result<VerificationTarget, QueryError> {
    let projection = cassie.catalog.get_materialized_projection(&statement.name);
    let versions = projection.as_ref().map(|projection| {
        projection
            .versions
            .iter()
            .map(|version| VersionFacts {
                version_id: &version.version_id,
                output_collection: &version.output_collection,
            })
            .collect::<Vec<_>>()
    });
    let facts = projection
        .as_ref()
        .zip(versions.as_ref())
        .map(|(projection, versions)| ProjectionFacts {
            collection: &projection.collection,
            active_version: projection.active_version.as_deref(),
            versions,
            materialized_output: projection
                .materialized
                .as_ref()
                .map(|materialized| materialized.output_collection.as_str()),
        });
    resolve_verification_target_facts(
        &statement.name,
        statement.version_id.as_deref(),
        facts,
        || cassie.catalog.exists(&statement.name),
    )
    .map_err(|error| QueryError::General(error.to_string()))
}

fn u64_to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}
