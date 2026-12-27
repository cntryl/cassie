use super::types::ExecutionBreakdownDurations;
use super::{
    build_select_result, dml_command, execute_physical_plan_with_parameter_oids,
    execute_plan_with_execution_breakdown, materialized_projection,
    materialized_projection_maintenance, plan_execution_env_with_parameter_oids,
    plan_needs_user_functions, rollups, Arc, Cassie, CassieSession, CteContext,
    ExecutionBreakdownOutput, FunctionMeta, HashMap, Instant, LogicalPlan, PhysicalPlan,
    QueryError, Value,
};
use crate::app::StatementReadControls;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::QueryResult;

/// # Errors
///
/// Returns an error when validation, storage, or execution fails.
pub fn run(
    cassie: &Cassie,
    plan: PhysicalPlan,
    params: Vec<Value>,
) -> Result<QueryResult, QueryError> {
    let controls = cassie.runtime.query_controls(std::time::Instant::now());
    let plan = Arc::new(plan);
    run_with_controls(cassie, &plan, params, &controls)
}

/// # Errors
///
/// Returns an error when validation, storage, or execution fails.
pub fn run_with_controls(
    cassie: &Cassie,
    plan: &Arc<PhysicalPlan>,
    params: Vec<Value>,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    run_with_session_controls(cassie, None, plan, params, controls)
}

#[doc(hidden)]
pub fn run_with_execution_breakdown(
    cassie: &Cassie,
    plan: PhysicalPlan,
    params: Vec<Value>,
) -> Result<ExecutionBreakdownOutput, QueryError> {
    let controls = cassie.runtime.query_controls(std::time::Instant::now());
    let plan = Arc::new(plan);
    run_with_execution_breakdown_controls(cassie, &plan, params, &controls)
}

fn run_with_execution_breakdown_controls(
    cassie: &Cassie,
    plan: &Arc<PhysicalPlan>,
    params: Vec<Value>,
    controls: &QueryExecutionControls,
) -> Result<ExecutionBreakdownOutput, QueryError> {
    cassie
        .check_storage_recovery_required()
        .map_err(QueryError::from)?;
    let _entry_read_scope = crate::app::StatementReadScope::enter(None);
    let _entry_overlay_scope = crate::app::SessionReadScope::enter(None);
    let _publication_controls =
        crate::midge::adapter::PublicationControlScope::enter(Some(controls));
    if plan.logical.command.is_none() {
        crate::sql::pagination::guard_plan_depth(&plan.logical, controls)?;
    }
    check_constants(&plan.logical, controls, &params)?;
    let params = params.into_boxed_slice();
    let user_functions = user_functions_for_plan(cassie, None, &plan.logical);

    if let Some(command) = plan.logical.command.as_ref() {
        let started = Instant::now();
        let result = dml_command::execute_command(
            cassie,
            None,
            command,
            &params,
            &user_functions,
            controls,
        )?;
        let breakdown = ExecutionBreakdownDurations {
            result_build: started.elapsed(),
            ..Default::default()
        };
        return Ok(ExecutionBreakdownOutput {
            result,
            breakdown: breakdown.into_micros(),
        });
    }

    let statement_controls = select_read_controls(cassie, None, &plan.logical, controls)?;
    let controls = &statement_controls;
    let (_read_scope, _overlay_scope) = enter_statement_read(controls);
    let mut cte_context = CteContext::new();
    let (rows, mut breakdown) = execute_plan_with_execution_breakdown(
        cassie,
        None,
        &plan.logical,
        &mut cte_context,
        &user_functions,
        &params,
        controls,
    )?;

    let result_started = Instant::now();
    let result = build_select_result(
        cassie,
        None,
        plan,
        super::owned_rows::OwnedRows::untracked(rows),
        &user_functions,
        controls,
    )?;
    breakdown.result_build += result_started.elapsed();
    Ok(ExecutionBreakdownOutput {
        result,
        breakdown: breakdown.into_micros(),
    })
}

pub(crate) fn run_with_session_controls(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &Arc<PhysicalPlan>,
    params: Vec<Value>,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    run_with_session_parameter_oids(cassie, session, plan, params, &[], controls)
}

pub(crate) fn run_with_session_parameter_oids(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &Arc<PhysicalPlan>,
    params: Vec<Value>,
    parameter_type_oids: &[i32],
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    run_with_session_parameter_oids_for_operation(
        cassie,
        session,
        plan,
        params,
        parameter_type_oids,
        (controls, None),
    )
}

pub(crate) fn run_with_session_parameter_oids_for_operation(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &Arc<PhysicalPlan>,
    params: Vec<Value>,
    parameter_type_oids: &[i32],
    scope: (
        &QueryExecutionControls,
        Option<&crate::app::FailureAuthority>,
    ),
) -> Result<QueryResult, QueryError> {
    let (controls, authority) = scope;
    cassie
        .check_storage_recovery_required()
        .map_err(QueryError::from)?;
    let _entry_read_scope = crate::app::StatementReadScope::enter(None);
    let _entry_overlay_scope = crate::app::SessionReadScope::enter(None);
    let _publication_controls =
        crate::midge::adapter::PublicationControlScope::enter(Some(controls));
    if plan.logical.command.is_none() {
        crate::sql::pagination::guard_plan_depth(&plan.logical, controls)?;
    }
    check_constants(&plan.logical, controls, &params)?;
    let params = params.into_boxed_slice();
    let user_functions = user_functions_for_plan(cassie, session, &plan.logical);
    let inputs = super::modifying_ctes::StatementInputs {
        cassie,
        session,
        params: &params,
        user_functions: &user_functions,
        controls,
        authority,
    };
    if let Some(result) = super::modifying_ctes::run(&inputs, plan)? {
        return Ok(result);
    }

    if let Some(command) = plan.logical.command.as_ref() {
        return dml_command::execute_command_for_operation(
            cassie,
            session,
            command,
            &params,
            &user_functions,
            (controls, authority),
        );
    }

    let statement_controls = select_read_controls(cassie, session, &plan.logical, controls)?;
    let controls = &statement_controls;
    let (_read_scope, _overlay_scope) = enter_statement_read(controls);
    if let Some(result) = super::window_exec::projected_frames::try_run(
        cassie,
        session,
        &plan.logical,
        &user_functions,
        controls,
    )? {
        return Ok(result);
    }
    let mut cte_context = CteContext::new();
    let env = plan_execution_env_with_parameter_oids(
        cassie,
        session,
        &user_functions,
        &params,
        parameter_type_oids,
        controls,
    );
    let rows = execute_physical_plan_with_parameter_oids(&env, plan.as_ref(), &mut cte_context)?;

    super::result::build_shared_select_result(
        cassie,
        session,
        plan,
        rows,
        &user_functions,
        controls,
    )
}

pub(crate) fn refresh_rollups_for_source_external(
    cassie: &Cassie,
    source: &str,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    refresh_rollups_for_source_with_report_external(
        cassie,
        source,
        &cassie_storage::adapter::documents::RollupSourceChangeReport::default(),
        None,
        controls,
        false,
    )
}

pub(crate) fn refresh_rollups_for_source_with_report_external(
    cassie: &Cassie,
    source: &str,
    report: &cassie_storage::adapter::documents::RollupSourceChangeReport,
    acknowledged: Option<(u64, Option<u64>)>,
    controls: &QueryExecutionControls,
    replayable_local_buffered: bool,
) -> Result<(), QueryError> {
    let functions = cassie.catalog.list_functions();
    let user_functions = if cassie.database_catalog_enforced() {
        let database = crate::catalog::relation_database_name(source)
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
    rollups::refresh_rollups_for_source(
        cassie,
        source,
        report,
        acknowledged,
        &user_functions,
        controls,
        replayable_local_buffered,
    )
}

pub(crate) fn mark_source_projections_stale_external(
    cassie: &Cassie,
    source: &str,
) -> Result<(), QueryError> {
    materialized_projection::mark_source_projections_stale(cassie, source)
}

/// Marks what is derived from a truncated table stale, once the truncation is
/// published.
pub(crate) fn mark_truncated_source_stale(cassie: &Cassie, source: &str) -> Result<(), QueryError> {
    rollups::mark_source_rollups_stale(cassie, source)?;
    materialized_projection::mark_source_projections_stale(cassie, source)
}

/// Whether the open transaction of `session` changed or truncated `source`, so
/// that what is derived from the published rows does not answer for it.
pub(super) fn changed_in_transaction(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    source: &str,
) -> bool {
    session.is_some_and(|session| {
        session.has_collection_changes(source)
            || cassie
                .catalog
                .collection_storage_id(source)
                .is_some_and(|id| session.has_truncated(id))
    })
}

pub(crate) fn sync_derived_maintenance_debt_external(
    cassie: &Cassie,
    source: &str,
) -> Result<(), QueryError> {
    rollups::sync_rollup_debt_catalog(cassie, source)?;
    materialized_projection_maintenance::sync_debt_catalog(cassie, source)
}

pub(crate) fn rollup_rewrite_name_for_plan(cassie: &Cassie, plan: &LogicalPlan) -> Option<String> {
    rollups::rewrite_name_for_plan(cassie, plan)
}

fn user_functions_for_plan(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &LogicalPlan,
) -> HashMap<String, FunctionMeta> {
    if plan.command.is_some() || plan_needs_user_functions(plan) {
        cassie.user_functions_for_session(session)
    } else {
        HashMap::new()
    }
}

fn select_read_controls(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &LogicalPlan,
    controls: &QueryExecutionControls,
) -> Result<QueryExecutionControls, QueryError> {
    if super::plan_needs_statement_data(plan) {
        statement_read_controls(cassie, session, controls)
    } else {
        Ok(controls.with_statement_read(None))
    }
}

pub(super) fn statement_read_controls(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    controls: &QueryExecutionControls,
) -> Result<QueryExecutionControls, QueryError> {
    let database = session
        .and_then(|session| session.database.as_deref())
        .unwrap_or(&cassie.default_database);
    statement_read_controls_for_database(cassie, session, database, controls)
}

pub(super) fn statement_read_controls_for_database(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    database: &str,
    controls: &QueryExecutionControls,
) -> Result<QueryExecutionControls, QueryError> {
    let matching = controls.statement_read().filter(|owner| {
        owner.matches(&cassie.midge, database)
            && owner
                .overlay()
                .is_none_or(|overlay| !overlay.is_collection_scoped())
            && session.is_none_or(|session| {
                owner
                    .overlay()
                    .is_some_and(|overlay| overlay.matches_session(session))
            })
    });
    let owner = if let Some(owner) = matching {
        Arc::clone(owner)
    } else if let Some(session) = session {
        session.capture_statement_read(&cassie.midge, database, controls)?
    } else {
        crate::app::StatementDataRead::capture(&cassie.midge, database, controls)?
    };
    Ok(controls.with_statement_read(Some(owner)))
}

pub(super) fn enter_statement_read(
    controls: &QueryExecutionControls,
) -> (crate::app::StatementReadScope, crate::app::SessionReadScope) {
    let read_scope = crate::app::StatementReadScope::enter(controls.statement_read());
    let overlay_scope = crate::app::SessionReadScope::enter(
        controls.statement_read().and_then(|owner| owner.overlay()),
    );
    (read_scope, overlay_scope)
}

/// A data-modifying CTE's working fork inherits the command's original read
/// map, while the fork's live staged map continues to receive its mutations.
pub(super) fn working_statement_read_controls(
    cassie: &Cassie,
    original: Option<&CassieSession>,
    working: &CassieSession,
    controls: &QueryExecutionControls,
) -> Result<QueryExecutionControls, QueryError> {
    let database = working
        .database
        .as_deref()
        .unwrap_or(&cassie.default_database);
    let matching = controls.statement_read().filter(|owner| {
        owner.matches(&cassie.midge, database)
            && original.is_some_and(|original| {
                owner
                    .overlay()
                    .is_some_and(|overlay| overlay.matches_session(original))
            })
    });
    let Some(owner) = matching else {
        return Ok(controls.clone());
    };
    let rebound = working.rebind_statement_read(owner, controls)?;
    Ok(controls.with_statement_read(Some(rebound)))
}

fn check_constants(
    plan: &super::LogicalPlan,
    controls: &QueryExecutionControls,
    parameters: &[Value],
) -> Result<(), QueryError> {
    if parameters.is_empty() {
        super::constant_planning::check_plan(plan, controls)
    } else {
        super::constant_planning::check_plan_with_parameters(plan, controls, parameters)
    }
}

#[cfg(test)]
mod no_data_tests {
    use super::*;

    #[test]
    fn should_skip_statement_owner_for_table_free_execution() {
        // Arrange
        let path =
            std::env::temp_dir().join(format!("cassie-no-data-owner-{}", uuid::Uuid::new_v4()));
        let cassie = Cassie::new_with_data_dir(&path).expect("Cassie");
        cassie.startup().expect("startup");
        let session = cassie.create_session("reader", Some("catalogdb".into()));
        let parsed =
            crate::sql::parse_statement("SELECT EXISTS (SELECT 1)").expect("table-free query");
        let bound =
            crate::sql::binder::bind(parsed, &cassie.catalog).expect("bind default metadata scope");
        let plan = crate::planner::logical::plan(&bound).expect("logical plan");
        let controls = cassie.runtime.query_controls(Instant::now());
        // Act
        let selected = select_read_controls(&cassie, Some(&session), &plan, &controls)
            .expect("no Data dependency");
        // Assert
        assert!(selected.statement_read().is_none());
        assert_eq!(selected.current_query_memory_bytes(), 0);
        assert_eq!(selected.peak_query_memory_bytes(), 0);
        drop(selected);
        drop(controls);
        drop(session);
        cassie.shutdown();
        drop(cassie);
        std::fs::remove_dir_all(path).expect("strict no-Data cleanup");
    }
}
