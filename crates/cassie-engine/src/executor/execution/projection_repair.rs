use cassie_runtime::controls::QueryExecutionControls;
use std::time::{SystemTime, UNIX_EPOCH};

use super::command_output::Cell;
use super::{catalog, Cassie, DataType, QueryError};
use crate::sql::ast::{
    ProjectionDiffTarget, ProjectionRepairScope, ProjectionVerificationMode,
    RepairProjectionStatement, VerifyProjectionStatement,
};
use cassie_maintenance::projections::repair_plan::{
    self, IntegrityFacts, ProjectionFacts, RepairPlan,
};
use cassie_maintenance::projections::verification::VersionFacts;
use cassie_runtime::QueryResult;

pub(crate) fn repair_projection_column_definitions() -> [(&'static str, DataType); 11] {
    [
        ("state", DataType::Text),
        ("projection_name", DataType::Text),
        ("scope", DataType::Text),
        ("target_collection", DataType::Text),
        ("action", DataType::Text),
        ("executable", DataType::Boolean),
        ("verification_required", DataType::Text),
        ("post_verification_state", DataType::Text),
        ("report_id", DataType::Text),
        ("affected_objects", DataType::Text),
        ("last_error", DataType::Text),
    ]
}

pub(super) fn plan_repair_projection(
    cassie: &Cassie,
    target: &ProjectionDiffTarget,
    scope: ProjectionRepairScope,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let mut plan = build_repair_plan(cassie, target, scope)?;
    plan.post_verification_state = "pending".to_string();
    repair_result("PLAN REPAIR PROJECTION", "planned", "", &plan, controls)
}

pub(super) fn repair_projection(
    cassie: &Cassie,
    statement: &RepairProjectionStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let mut plan = build_repair_plan(cassie, &statement.target, statement.scope)?;
    if !plan.executable {
        return Err(QueryError::General(format!(
            "repair scope '{}' is not executable by Cassie",
            statement.scope.as_str()
        )));
    }

    plan.post_verification_state = "verified".to_string();
    let report_id = format!(
        "repair-{}-{}-{}",
        plan.projection_name,
        statement.scope.as_str(),
        now_ms()
    );
    let output = repair_result(
        "REPAIR PROJECTION",
        "completed",
        &report_id,
        &plan,
        controls,
    )?;
    execute_repair_action(cassie, &plan, controls)?;
    let state = super::materialized_projection::verify_projection_state(
        cassie,
        &VerifyProjectionStatement {
            name: statement.target.name.clone(),
            version_id: statement.target.version_id.clone(),
            mode: ProjectionVerificationMode::Full,
        },
        controls,
    )?;
    if state != catalog::ProjectionVerificationState::Verified {
        return Err(QueryError::General(format!(
            "repair scope '{}' failed post-verification with state '{}'",
            statement.scope.as_str(),
            state.as_str()
        )));
    }

    let report = catalog::ProjectionRepairReportMeta {
        report_id: report_id.clone(),
        created_ms: now_ms(),
        projection_name: plan.projection_name.clone(),
        target: plan.target_collection.clone(),
        version_id: plan.version_id.clone(),
        scope: plan.scope.as_str().to_string(),
        action: plan.action.clone(),
        state: "completed".to_string(),
        executable: true,
        affected_objects: plan.affected_objects.clone(),
        source_report_state: plan.source_report_state.clone(),
        source_mismatch_count: plan.source_mismatch_count,
        source_missing_count: plan.source_missing_count,
        source_stale_count: plan.source_stale_count,
        verification_required: plan.verification_required.clone(),
        post_verification_state: plan.post_verification_state.clone(),
        last_error: None,
    };
    let gated_projection = report.projection_name.clone();
    cassie
        .midge
        .with_collection_gates(std::slice::from_ref(&gated_projection), || {
            cassie
                .midge
                .put_projection_repair_report(&report)
                .map_err(|error| QueryError::General(error.to_string()))?;
            cassie
                .catalog
                .register_projection_repair_report(report.clone());
            Ok::<(), QueryError>(())
        })?;

    Ok(output)
}

fn build_repair_plan(
    cassie: &Cassie,
    target: &ProjectionDiffTarget,
    scope: ProjectionRepairScope,
) -> Result<RepairPlan, QueryError> {
    let metadata = projection_metadata(cassie, &target.name)?;
    let versions = metadata
        .versions
        .iter()
        .map(|version| VersionFacts {
            version_id: &version.version_id,
            output_collection: &version.output_collection,
        })
        .collect::<Vec<_>>();
    let projection = ProjectionFacts {
        collection: &metadata.collection,
        materialized: metadata.kind == catalog::ProjectionKind::Materialized,
        active_version: metadata.active_version.as_deref(),
        versions: &versions,
        materialized_output: metadata
            .materialized
            .as_ref()
            .map(|materialized| materialized.output_collection.as_str()),
    };
    let integrity = &metadata.integrity;
    let facts = IntegrityFacts {
        has_verification_record: integrity.completed_ms.is_some() || !integrity.mode.is_empty(),
        mode: &integrity.mode,
        target: integrity.target.as_deref(),
        version_id: integrity.version_id.as_deref(),
        state: integrity.state.as_str(),
        repairable: integrity.repairable,
        mismatch_count: integrity.mismatch_count,
        missing_count: integrity.missing_count,
        stale_count: integrity.stale_count,
    };
    repair_plan::build_repair_plan(&projection, &facts, target, scope)
        .map_err(|error| QueryError::General(error.to_string()))
}

fn execute_repair_action(
    cassie: &Cassie,
    plan: &RepairPlan,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    match plan.scope {
        ProjectionRepairScope::Row | ProjectionRepairScope::Range => cassie
            .midge
            .rebuild_projection_hashes(&plan.target_collection)
            .map(|_| ())
            .map_err(|error| QueryError::General(error.to_string())),
        ProjectionRepairScope::Index => cassie
            .midge
            .with_collection_write_gates(std::slice::from_ref(&plan.target_collection), || {
                execute_index_repair(cassie, &plan.target_collection)
            }),
        ProjectionRepairScope::ProjectionVersion => {
            execute_projection_version_repair(cassie, plan, controls)
        }
        ProjectionRepairScope::FullRebuild => execute_full_rebuild_repair(cassie, plan, controls),
    }
}

fn execute_projection_version_repair(
    cassie: &Cassie,
    plan: &RepairPlan,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    let metadata = cassie
        .catalog
        .get_materialized_projection(&plan.projection_name)
        .ok_or_else(|| {
            QueryError::General(format!(
                "materialized projection '{}' does not exist",
                plan.projection_name
            ))
        })?;
    let version_id = plan.version_id.as_deref().ok_or_else(|| {
        QueryError::General("projection-version repair requires an explicit version".to_string())
    })?;
    let version = metadata
        .versions
        .iter()
        .find(|version| version.version_id == version_id)
        .ok_or_else(|| {
            QueryError::General(format!("projection version '{version_id}' does not exist"))
        })?;
    if version.output_collection != plan.target_collection {
        return Err(QueryError::General(format!(
            "integrity report target does not match projection version '{version_id}'"
        )));
    }
    let mut gated_collections = vec![plan.target_collection.clone()];
    if let Some(materialized) = metadata.materialized.as_ref() {
        gated_collections.extend(materialized.source_collections.iter().cloned());
    }
    let functions = cassie.catalog.list_functions();
    let user_functions = if cassie.database_catalog_enforced() {
        let database = crate::catalog::relation_database_name(&plan.target_collection)
            .unwrap_or_else(|| cassie.default_database.clone());
        crate::catalog::function_resolution::functions_for_database(&functions, &database)
    } else {
        crate::catalog::function_resolution::functions_for_scope(
            &functions,
            &cassie.default_database,
            &[crate::catalog::DEFAULT_SCHEMA.to_string()],
            false,
        )
    };
    cassie
        .midge
        .with_collection_write_gates(&gated_collections, || {
            super::materialized_projection_versions::repair_materialized_projection_version(
                cassie,
                &plan.projection_name,
                version_id,
                &user_functions,
                controls,
            )
        })
}

fn execute_full_rebuild_repair(
    cassie: &Cassie,
    plan: &RepairPlan,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    let metadata = cassie
        .catalog
        .get_materialized_projection(&plan.projection_name)
        .ok_or_else(|| {
            QueryError::General(format!(
                "materialized projection '{}' does not exist",
                plan.projection_name
            ))
        })?;
    let mut gated_collections = vec![plan.target_collection.clone()];
    if let Some(materialized) = metadata.materialized.as_ref() {
        gated_collections.extend(materialized.source_collections.iter().cloned());
    }
    let functions = cassie.catalog.list_functions();
    let user_functions = if cassie.database_catalog_enforced() {
        let database = crate::catalog::relation_database_name(&plan.target_collection)
            .unwrap_or_else(|| cassie.default_database.clone());
        crate::catalog::function_resolution::functions_for_database(&functions, &database)
    } else {
        crate::catalog::function_resolution::functions_for_scope(
            &functions,
            &cassie.default_database,
            &[crate::catalog::DEFAULT_SCHEMA.to_string()],
            false,
        )
    };
    super::materialized_projection::refresh_materialized_projection_data(
        cassie,
        &plan.projection_name,
        &user_functions,
        controls,
        &gated_collections,
    )
}

fn execute_index_repair(cassie: &Cassie, collection: &str) -> Result<(), QueryError> {
    cassie
        .midge
        .rebuild_scalar_indexes_for_collection(collection)
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie
        .midge
        .rebuild_time_series_indexes_for_collection(collection)
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie
        .midge
        .rebuild_column_batches_for_collection(collection)
        .map_err(|error| QueryError::General(error.to_string()))?;
    let vector_indexes = cassie
        .midge
        .list_vector_indexes()
        .map_err(|error| QueryError::General(error.to_string()))?;
    for index in vector_indexes
        .into_iter()
        .filter(|index| index.collection.eq_ignore_ascii_case(collection))
    {
        cassie
            .midge
            .rebuild_normalized_vectors_for_index(&index)
            .map_err(|error| QueryError::General(error.to_string()))?;
    }
    cassie
        .midge
        .refresh_hnsw_indexes_for_collection(collection)
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie
        .midge
        .refresh_ivfflat_indexes_for_collection(collection)
        .map_err(|error| QueryError::General(error.to_string()))?;
    Ok(())
}

fn projection_metadata(cassie: &Cassie, name: &str) -> Result<catalog::ProjectionMeta, QueryError> {
    cassie
        .catalog
        .get_materialized_projection(name)
        .or_else(|| cassie.catalog.get_projection_metadata(name))
        .ok_or_else(|| {
            QueryError::General(format!("projection or collection '{name}' does not exist"))
        })
}

fn repair_result(
    command: &str,
    state: &str,
    report_id: &str,
    plan: &RepairPlan,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let mut result =
        super::command_output::columns(command, &repair_projection_column_definitions(), controls)?;
    super::command_output::push_row(
        &mut result,
        &[
            Cell::Text(state),
            Cell::Text(&plan.projection_name),
            Cell::Text(plan.scope.as_str()),
            Cell::Text(&plan.target_collection),
            Cell::Text(&plan.action),
            Cell::Bool(plan.executable),
            Cell::Text(&plan.verification_required),
            Cell::Text(&plan.post_verification_state),
            Cell::Text(report_id),
            Cell::Joined(&plan.affected_objects),
            Cell::Text(plan.last_error.as_deref().unwrap_or_default()),
        ],
        controls,
    )?;
    Ok(result.finish()?)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or_default(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
#[path = "projection_repair_admission_tests.rs"]
mod admission_tests;
