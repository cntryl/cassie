#[path = "dispatch/exists_binding.rs"]
mod exists_binding;
#[path = "dispatch/exists_predicate.rs"]
mod exists_predicate;
#[path = "dispatch/mixed_execution.rs"]
mod mixed_execution;
#[path = "dispatch/predicates.rs"]
mod predicates;
pub(super) use exists_binding::build_exists_logical_plan_with_fields;

#[cfg(test)]
#[path = "dispatch/relational_boundary_tests.rs"]
mod relational_boundary_tests;

use crate::catalog::CatalogQueryIndexes;
use super::types::ExecutionBreakdownDurations;
use super::{
    analytical_projection, batch, execute_cte, index_read, ordered_read, projected_read, rollups,
    scored, source, BatchRow, Cassie, CassieSession, CteContext, Expr, FunctionMeta, HashMap,
    Instant, LogicalPlan, PhysicalPlan, QueryError, QuerySource, SelectItem, Value,
};
use cassie_runtime::controls::QueryExecutionControls;

type ExprResolution = Result<Expr, QueryError>;
type AccessPathResult = Result<Option<Vec<BatchRow>>, QueryError>;
type AccessPathFn = for<'a> fn(&mut AccessPathContext<'a>) -> AccessPathResult;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AccessPathRoute {
    ScalarIndex,
}

struct AccessPathExecutor {
    execute: AccessPathFn,
    records_mixed_optimization: bool,
    route: Option<AccessPathRoute>,
}

pub(super) struct PlanExecutionEnv<'a> {
    pub(super) cassie: &'a Cassie,
    pub(super) session: Option<&'a CassieSession>,
    pub(super) binding_context: Option<&'a cassie_binder::BindingContext>,
    pub(super) user_functions: &'a HashMap<String, FunctionMeta>,
    pub(super) params: &'a [Value],
    pub(super) parameter_type_oids: &'a [i32],
    pub(super) controls: &'a QueryExecutionControls,
}

struct AccessPathContext<'a> {
    env: &'a PlanExecutionEnv<'a>,
    physical: Option<&'a PhysicalPlan>,
    plan: &'a LogicalPlan,
    cte_context: &'a mut CteContext,
    mixed_execution: Option<String>,
    has_literal_limit: bool,
}

#[derive(Clone, Copy)]
pub(super) struct ExistsResolutionContext<'a> {
    pub(super) cassie: &'a Cassie,
    pub(super) session: Option<&'a CassieSession>,
    pub(super) binding_context: Option<&'a cassie_binder::BindingContext>,
    pub(super) cte_context: &'a CteContext,
    pub(super) user_functions: &'a HashMap<String, FunctionMeta>,
    pub(super) params: &'a [Value],
    pub(super) parameter_type_oids: &'a [i32],
    pub(super) controls: &'a QueryExecutionControls,
    /// The enclosing row a correlated subquery is evaluated against.
    pub(super) outer_row: Option<&'a BatchRow>,
}

const ACCESS_PATH_EXECUTORS: &[AccessPathExecutor] = &[
    AccessPathExecutor {
        execute: vector_distance_path,
        records_mixed_optimization: true,
        route: None,
    },
    AccessPathExecutor {
        execute: scored_search_path,
        records_mixed_optimization: true,
        route: None,
    },
    AccessPathExecutor {
        execute: analytical_projection_path,
        records_mixed_optimization: false,
        route: None,
    },
    AccessPathExecutor {
        execute: scalar_index_path,
        records_mixed_optimization: true,
        route: Some(AccessPathRoute::ScalarIndex),
    },
    AccessPathExecutor {
        execute: ordered_column_path,
        records_mixed_optimization: true,
        route: None,
    },
    AccessPathExecutor {
        execute: projected_filtered_path,
        records_mixed_optimization: true,
        route: None,
    },
    AccessPathExecutor {
        execute: rollup_path,
        records_mixed_optimization: true,
        route: None,
    },
];

pub(super) fn execute_plan(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &LogicalPlan,
    cte_context: &mut CteContext,
    user_functions: &HashMap<String, FunctionMeta>,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, QueryError> {
    let env = plan_execution_env_with_parameter_oids(
        cassie,
        session,
        user_functions,
        params,
        &[],
        controls,
    );
    execute_plan_with_parameter_oids(&env, plan, cte_context)
}

pub(super) fn execute_plan_with_parameter_oids(
    env: &PlanExecutionEnv<'_>,
    plan: &LogicalPlan,
    cte_context: &mut CteContext,
) -> Result<Vec<BatchRow>, QueryError> {
    execute_plan_with_outer_row(env, plan, cte_context, None)
}

#[cfg(test)]
pub(super) fn execute_physical_plan(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    physical: &PhysicalPlan,
    cte_context: &mut CteContext,
    user_functions: &HashMap<String, FunctionMeta>,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<super::owned_rows::OwnedRows, QueryError> {
    let env = plan_execution_env_with_parameter_oids(
        cassie,
        session,
        user_functions,
        params,
        &[],
        controls,
    );
    execute_physical_plan_with_parameter_oids(&env, physical, cte_context)
}

pub(super) fn execute_physical_plan_with_parameter_oids(
    env: &PlanExecutionEnv<'_>,
    physical: &PhysicalPlan,
    cte_context: &mut CteContext,
) -> Result<super::owned_rows::OwnedRows, QueryError> {
    execute_plan_with_physical(env, Some(physical), &physical.logical, cte_context, None)
}

pub(super) fn plan_execution_env_with_parameter_oids<'a>(
    cassie: &'a Cassie,
    session: Option<&'a CassieSession>,
    user_functions: &'a HashMap<String, FunctionMeta>,
    params: &'a [Value],
    parameter_type_oids: &'a [i32],
    controls: &'a QueryExecutionControls,
) -> PlanExecutionEnv<'a> {
    PlanExecutionEnv {
        cassie,
        session,
        binding_context: None,
        user_functions,
        params,
        parameter_type_oids,
        controls,
    }
}

pub(super) fn plan_execution_env_with_binding_context<'a>(
    cassie: &'a Cassie,
    session: Option<&'a CassieSession>,
    binding_context: &'a cassie_binder::BindingContext,
    user_functions: &'a HashMap<String, FunctionMeta>,
    params: &'a [Value],
    parameter_type_oids: &'a [i32],
    controls: &'a QueryExecutionControls,
) -> PlanExecutionEnv<'a> {
    PlanExecutionEnv {
        cassie,
        session,
        binding_context: Some(binding_context),
        user_functions,
        params,
        parameter_type_oids,
        controls,
    }
}

pub(super) fn execute_plan_with_outer_row(
    env: &PlanExecutionEnv<'_>,
    plan: &LogicalPlan,
    cte_context: &mut CteContext,
    outer_row: Option<&BatchRow>,
) -> Result<Vec<BatchRow>, QueryError> {
    execute_plan_with_physical(env, None, plan, cte_context, outer_row)
        .map(super::owned_rows::OwnedRows::into_legacy)
}

/// Restricts materialized WITH relations to the child query that declares them.
pub(super) fn execute_child_plan(
    env: &PlanExecutionEnv<'_>,
    plan: &LogicalPlan,
    cte_context: &mut CteContext,
    outer_row: Option<&BatchRow>,
) -> Result<Vec<BatchRow>, QueryError> {
    if plan.ctes.is_empty() {
        return execute_plan_with_outer_row(env, plan, cte_context, outer_row);
    }
    let mut lexical_context = cte_context.copy(env.controls)?;
    execute_plan_with_outer_row(env, plan, &mut lexical_context, outer_row)
}

fn execute_plan_with_physical(
    env: &PlanExecutionEnv<'_>,
    physical: Option<&PhysicalPlan>,
    plan: &LogicalPlan,
    cte_context: &mut CteContext,
    outer_row: Option<&BatchRow>,
) -> Result<super::owned_rows::OwnedRows, QueryError> {
    check_timeout(env.controls)?;
    if plan.command.is_some() {
        return Err(QueryError::General(
            "cannot execute command plans in CTE context".into(),
        ));
    }

    let has_literal_limit = matches!(plan.limit, Some(Expr::IntegerLiteral(_)));
    let resolved_physical;
    let (plan, physical, _bound_memory) =
        if crate::sql::pagination::plan_needs_resolution(plan, env.controls)? {
            let (resolved, reservation) =
                crate::sql::pagination::resolve_plan(plan, env.params, env.controls)
                    .map_err(QueryError::from)?;
            let indexes = env.cassie.catalog.list_query_indexes(&resolved.collection);
            let not_null = env.cassie.catalog.not_null_fields(&resolved.collection);
            resolved_physical = cassie_planner::physical::build_with_indexes_and_not_null_fields(
                resolved,
                &indexes,
                &not_null,
                &env.cassie.catalog.cardinality_snapshot(),
            );
            (
                &resolved_physical.logical,
                Some(&resolved_physical),
                Some(reservation),
            )
        } else {
            (plan, physical, None)
        };

    // A CTE body is an input relation: the result-row cap applies to the
    // final result only and must not truncate it.
    let cte_controls = env.controls.for_uncapped_input();
    let live_ctes = cassie_planner::used(
        &crate::planner::cte_reachability::plan_parts(plan),
        &cte_controls,
    )?;
    for (index, cte) in plan.ctes.iter().enumerate() {
        if !live_ctes.contains(index) {
            continue;
        }
        let cte_env = PlanExecutionEnv {
            controls: &cte_controls,
            ..*env
        };
        let rows = execute_cte(&cte_env, cte, cte_context, outer_row)?;
        let _name_memory = cte_controls.reserve_query_memory(cte.name.len())?;
        cte_context.insert(&cte.name, rows, &cte_controls)?;
    }

    let resolved_plan;
    let _exists_memory;
    let has_unresolved_exists =
        super::exists_plan::plan_has_unresolved_exists(plan, env.user_functions);
    let (plan, physical) = if has_unresolved_exists {
        (resolved_plan, _exists_memory) = super::exists_plan::resolve_plan_exists(
            &ExistsResolutionContext {
                cassie: env.cassie,
                session: env.session,
                binding_context: env.binding_context,
                cte_context,
                user_functions: env.user_functions,
                params: env.params,
                parameter_type_oids: env.parameter_type_oids,
                controls: env.controls,
                outer_row,
            },
            plan,
        )?;
        // The physical plan was chosen for the unresolved plan.
        (&resolved_plan, None)
    } else {
        (plan, physical)
    };

    let mixed_execution = mixed_execution::mixed_execution_summary(plan);
    if outer_row.is_none() && !source_reads_materialized_projection(env.cassie, &plan.source) {
        let mut access_path_context = AccessPathContext {
            env,
            physical,
            plan,
            cte_context,
            mixed_execution: mixed_execution.clone(),
            has_literal_limit,
        };
        if let Some(rows) = execute_access_path_registry(&mut access_path_context)? {
            return Ok(super::owned_rows::OwnedRows::untracked(rows));
        }
    }

    if let Some(reason) = mixed_execution {
        env.cassie
            .runtime
            .record_mixed_execution_fallback(plan.collection.clone(), reason);
    }
    execute_source_plan(env, plan, cte_context, outer_row)
}

fn execute_source_plan(
    env: &PlanExecutionEnv<'_>,
    plan: &LogicalPlan,
    cte_context: &mut CteContext,
    outer_row: Option<&BatchRow>,
) -> Result<super::owned_rows::OwnedRows, QueryError> {
    let relational_controls =
        plan_has_cte_boundary(plan).then(|| env.controls.for_relational_scalar_cte());
    let source_env = source::source_execution_env_with_parameter_oids(
        env.cassie,
        env.session,
        env.user_functions,
        env.params,
        env.parameter_type_oids,
        relational_controls.as_ref().unwrap_or(env.controls),
    );
    let source_env = source::SourceExecutionEnv {
        binding_context: env.binding_context,
        ..source_env
    };
    source::execute_source_query_with_outer_row(&source_env, plan, cte_context, outer_row)
}

fn plan_has_cte_boundary(plan: &LogicalPlan) -> bool {
    source_has_cte_boundary(&plan.source)
        || plan
            .set
            .as_ref()
            .is_some_and(|set| select_has_cte_boundary(&set.right))
}

fn select_has_cte_boundary(select: &crate::sql::ast::SelectStatement) -> bool {
    source_has_cte_boundary(&select.source)
        || select
            .set
            .as_ref()
            .is_some_and(|set| select_has_cte_boundary(&set.right))
}

pub(super) fn source_has_cte_boundary(source: &crate::sql::ast::QuerySource) -> bool {
    use crate::sql::ast::QuerySource;
    match source {
        QuerySource::Cte(_) => true,
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            source_has_cte_boundary(source)
        }
        QuerySource::Join { left, right, .. } => {
            source_has_cte_boundary(left) || source_has_cte_boundary(right)
        }
        QuerySource::Subquery { select, .. } => select_has_cte_boundary(select),
        QuerySource::Collection(_)
        | QuerySource::TableFunction { .. }
        | QuerySource::Values { .. }
        | QuerySource::SingleRow => false,
    }
}

pub(super) fn preferred_access_path_route(
    physical: Option<&PhysicalPlan>,
) -> Option<AccessPathRoute> {
    let physical = physical?;
    physical.read.selected_index.as_ref()?;
    match physical.read.access_path {
        cassie_planner::physical::ReadAccessPath::IndexSeek
        | cassie_planner::physical::ReadAccessPath::PrefixScan
        | cassie_planner::physical::ReadAccessPath::RangeScan
        | cassie_planner::physical::ReadAccessPath::OrderedBoundedScan => {
            Some(AccessPathRoute::ScalarIndex)
        }
        _ => None,
    }
}

fn execute_access_path_registry(
    context: &mut AccessPathContext<'_>,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    if super::order_alias_shadow::order_alias_shadows_source(context.env.cassie, context.plan) {
        return Ok(None);
    }
    if context.has_literal_limit && context.cte_context.is_empty() {
        if let Some(rows) = source::try_execute_indexed_owner_top_k(context.env, context.plan)? {
            return Ok(Some(rows));
        }
    }
    let preferred_route = preferred_access_path_route(context.physical);
    if let Some(route) = preferred_route {
        if let Some(rows) = execute_access_path_route(route, context)? {
            record_mixed_optimization_if_needed(context);
            return Ok(Some(rows));
        }
    }

    for executor in ACCESS_PATH_EXECUTORS {
        if preferred_route.is_some() && executor.route == preferred_route {
            continue;
        }
        if let Some(rows) = (executor.execute)(context)? {
            if executor.records_mixed_optimization && context.mixed_execution.is_some() {
                record_mixed_optimization_if_needed(context);
            }
            return Ok(Some(rows));
        }
    }

    Ok(None)
}

fn execute_access_path_route(
    route: AccessPathRoute,
    context: &mut AccessPathContext<'_>,
) -> AccessPathResult {
    match route {
        AccessPathRoute::ScalarIndex => scalar_index_path(context),
    }
}

fn record_mixed_optimization_if_needed(context: &AccessPathContext<'_>) {
    if context.mixed_execution.is_some() {
        context
            .env
            .cassie
            .runtime
            .record_mixed_execution_optimized(context.plan.collection.clone());
    }
}

fn vector_distance_path(context: &mut AccessPathContext<'_>) -> AccessPathResult {
    scored::execute_vector_distance_top_k(
        context.env.cassie,
        context.env.session,
        context.env.user_functions,
        context.env.params,
        context.plan,
        context.env.controls,
    )
}

fn scored_search_path(context: &mut AccessPathContext<'_>) -> AccessPathResult {
    scored::execute_scored_search_top_k(
        context.env.cassie,
        context.env.session,
        context.env.user_functions,
        context.env.params,
        context.plan,
        context.env.controls,
    )
}

fn analytical_projection_path(context: &mut AccessPathContext<'_>) -> AccessPathResult {
    analytical_projection::try_execute_analytical_projection(
        context.env,
        context.plan,
        context.cte_context,
    )
}

fn scalar_index_path(context: &mut AccessPathContext<'_>) -> AccessPathResult {
    if context
        .physical
        .is_some_and(|p| p.join.strategy.as_deref() == Some(index_read::ordered_join::STRATEGY))
    {
        return context
            .env
            .cassie
            .execute_ordered_join(context.env, context.plan);
    }
    index_read::execute_scalar_index_read(
        context.env.cassie,
        context.env.session,
        context.physical,
        context.plan,
        context.env.user_functions,
        context.env.params,
        context.env.controls,
    )
}

fn ordered_column_path(context: &mut AccessPathContext<'_>) -> AccessPathResult {
    ordered_read::execute_ordered_column_top_k_with_functions(
        context.env.cassie,
        context.env.session,
        context.env.params,
        context.plan,
        context.env.user_functions,
        context.env.controls,
    )
}

fn projected_filtered_path(context: &mut AccessPathContext<'_>) -> AccessPathResult {
    projected_read::execute_projected_filtered_read(
        context.env.cassie,
        context.env.session,
        context.plan,
        context.env.user_functions,
        context.env.params,
        context.env.controls,
    )
}

fn rollup_path(context: &mut AccessPathContext<'_>) -> AccessPathResult {
    rollups::try_execute_rollup_query(
        context.env.cassie,
        context.env.session,
        context.plan,
        context.env.params,
        context.env.user_functions,
        context.env.controls,
    )
}

fn source_reads_materialized_projection(cassie: &Cassie, source: &QuerySource) -> bool {
    match source {
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            source_reads_materialized_projection(cassie, source)
        }
        QuerySource::Collection(name) => cassie.catalog.is_materialized_projection(name),
        QuerySource::Subquery { select, .. } => {
            source_reads_materialized_projection(cassie, &select.source)
        }
        QuerySource::Join { left, right, .. } => {
            source_reads_materialized_projection(cassie, left)
                || source_reads_materialized_projection(cassie, right)
        }
        QuerySource::Cte(_)
        | QuerySource::TableFunction { .. }
        | QuerySource::Values { .. }
        | QuerySource::SingleRow => false,
    }
}

pub(super) fn execute_plan_with_execution_breakdown(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &LogicalPlan,
    cte_context: &mut CteContext,
    user_functions: &HashMap<String, FunctionMeta>,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<(Vec<BatchRow>, ExecutionBreakdownDurations), QueryError> {
    let resolved;
    let (plan, _bound_memory) = if crate::sql::pagination::plan_needs_resolution(plan, controls)? {
        let (bound, reservation) = crate::sql::pagination::resolve_plan(plan, params, controls)?;
        resolved = bound;
        (&resolved, Some(reservation))
    } else {
        (plan, None)
    };
    if let Some(output) = projected_read::execute_projected_filtered_read_with_breakdown(
        cassie,
        session,
        plan,
        user_functions,
        params,
        controls,
    )? {
        return Ok(output);
    }

    let started = Instant::now();
    let rows = execute_plan(
        cassie,
        session,
        plan,
        cte_context,
        user_functions,
        params,
        controls,
    )?;
    let breakdown = ExecutionBreakdownDurations {
        scan: started.elapsed(),
        ..ExecutionBreakdownDurations::default()
    };
    Ok((rows, breakdown))
}

/// Resolves uncorrelated EXISTS predicates in a statement-level expression
/// (a DML filter) that has no enclosing CTE scope.
pub(super) fn resolve_statement_exists(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    expr: &Expr,
    user_functions: &HashMap<String, FunctionMeta>,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<Expr, QueryError> {
    let cte_context = CteContext::new();
    resolve_exists_expr(
        &ExistsResolutionContext {
            cassie,
            session,
            binding_context: None,
            cte_context: &cte_context,
            user_functions,
            params,
            parameter_type_oids: &[],
            controls,
            outer_row: None,
        },
        expr,
    )
}

pub(super) fn resolve_exists_expr(
    context: &ExistsResolutionContext<'_>,
    expr: &Expr,
) -> ExprResolution {
    match expr {
        Expr::Case {
            operand,
            branches,
            else_expr,
        } => {
            let operand = operand
                .as_ref()
                .map(|expr| resolve_exists_expr(context, expr).map(Box::new))
                .transpose()?;
            let mut resolved_branches = Vec::with_capacity(branches.len());
            for (when, then) in branches {
                resolved_branches.push((
                    resolve_exists_expr(context, when)?,
                    resolve_exists_expr(context, then)?,
                ));
            }
            let else_expr = else_expr
                .as_ref()
                .map(|expr| resolve_exists_expr(context, expr).map(Box::new))
                .transpose()?;
            Ok(Expr::Case {
                operand,
                branches: resolved_branches,
                else_expr,
            })
        }
        Expr::RowCompare(comparison) => resolve_row_exists_expr(context, comparison),
        Expr::Binary { left, op, right } => resolve_binary_exists_expr(context, left, op, right),
        Expr::TruthTest {
            expr,
            truth,
            negated,
        } => Ok(Expr::TruthTest {
            expr: Box::new(resolve_exists_expr(context, expr)?),
            truth: *truth,
            negated: *negated,
        }),
        Expr::IsNull { expr, negated } => resolve_is_null_exists_expr(context, expr, *negated),
        Expr::InList {
            expr,
            values,
            negated,
        } => resolve_in_list_exists_expr(context, expr, values, *negated),
        Expr::Between {
            expr,
            low,
            high,
            negated,
            symmetric,
        } => predicates::between(context, expr, low, high, *negated, *symmetric),
        Expr::Like {
            expr,
            pattern,
            escape,
            case_insensitive,
        } => predicates::like(context, expr, pattern, escape, *case_insensitive),
        Expr::Not { expr } => resolve_not_exists_expr(context, expr),
        Expr::UnaryNumeric { expr, op } => Ok(Expr::UnaryNumeric {
            expr: Box::new(resolve_exists_expr(context, expr)?),
            op: *op,
        }),
        Expr::IntegerNegate { expr, width } => Ok(Expr::IntegerNegate {
            expr: Box::new(resolve_exists_expr(context, expr)?),
            width: *width,
        }),
        Expr::Cast {
            expr,
            data_type,
            source_type,
            identity,
        } => resolve_cast_exists_expr(context, expr, data_type, source_type.as_ref(), *identity),
        Expr::Collate { expr, collation } => Ok(Expr::Collate {
            expr: Box::new(resolve_exists_expr(context, expr)?),
            collation: collation.clone(),
        }),
        Expr::ArraySubscript { array, subscripts } => {
            resolve_subscript_exists_expr(context, array, subscripts)
        }
        Expr::Exists(statement) => exists_predicate::execute(context, statement),
        Expr::Subquery(subquery) => super::subquery_eval::resolve(context, subquery),
        Expr::Column(_)
        | Expr::Param(_)
        | Expr::StringLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::IntegerLiteral(_)
        | Expr::NumericLiteral(_)
        | Expr::BoolLiteral(_)
        | Expr::Null => Ok(expr.clone()),
        Expr::Function(function) => {
            let mut function = function.clone();
            for argument in function.expressions_mut() {
                *argument = resolve_exists_expr(context, argument)?;
            }
            Ok(Expr::Function(function))
        }
    }
}

pub(super) fn resolve_exists_expr_with_local_args(
    context: &ExistsResolutionContext<'_>,
    expr: &Expr,
    local_args: Option<&HashMap<String, Value>>,
) -> ExprResolution {
    let Some(local_args) = local_args else {
        return resolve_exists_expr(context, expr);
    };
    context.controls.check_interruption()?;
    let (entries_bytes, names_bytes, values_bytes) = local_args.iter().try_fold(
        (0_usize, 0_usize, 0_usize),
        |(entries, names, values), (name, value)| {
            Ok::<_, QueryError>((
                cassie_runtime::memory::retained::add(
                    entries,
                    std::mem::size_of::<(String, Value)>(),
                )?,
                cassie_runtime::memory::retained::add(names, name.capacity())?,
                cassie_runtime::memory::retained::add(
                    values,
                    cassie_runtime::memory::retained::value_clone_bytes(value)?,
                )?,
            ))
        },
    )?;
    let memory_bytes = cassie_runtime::memory::retained::add(
        cassie_runtime::memory::retained::add(
            std::mem::size_of::<BatchRow>(),
            cassie_runtime::memory::retained::add(
                entries_bytes,
                cassie_runtime::memory::retained::hash_table_bytes::<(String, usize)>(
                    local_args.len(),
                )?,
            )?,
        )?,
        cassie_runtime::memory::retained::add(
            cassie_runtime::memory::retained::mul(names_bytes, 2)?,
            values_bytes,
        )?,
    )?;
    let memory = std::sync::Arc::new(context.controls.reserve_query_memory(memory_bytes)?);
    let row = BatchRow::new(
        local_args
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect(),
    )
    .with_query_memory(Some(memory));
    let scoped = ExistsResolutionContext {
        outer_row: Some(&row),
        ..*context
    };
    resolve_exists_expr(&scoped, expr)
}

fn resolve_subscript_exists_expr(
    context: &ExistsResolutionContext<'_>,
    array: &Expr,
    subscripts: &[crate::sql::ast::ArraySubscript],
) -> ExprResolution {
    Ok(Expr::ArraySubscript {
        array: Box::new(resolve_exists_expr(context, array)?),
        subscripts: subscripts
            .iter()
            .map(
                |subscript| -> Result<crate::sql::ast::ArraySubscript, QueryError> {
                    match subscript {
                        crate::sql::ast::ArraySubscript::Index(index) => {
                            Ok(crate::sql::ast::ArraySubscript::Index(resolve_exists_expr(
                                context, index,
                            )?))
                        }
                        crate::sql::ast::ArraySubscript::Slice { lower, upper } => {
                            Ok(crate::sql::ast::ArraySubscript::Slice {
                                lower: lower
                                    .as_ref()
                                    .map(|bound| resolve_exists_expr(context, bound))
                                    .transpose()?,
                                upper: upper
                                    .as_ref()
                                    .map(|bound| resolve_exists_expr(context, bound))
                                    .transpose()?,
                            })
                        }
                    }
                },
            )
            .collect::<Result<_, _>>()?,
    })
}

fn resolve_row_exists_expr(
    context: &ExistsResolutionContext<'_>,
    comparison: &crate::sql::ast::RowComparison,
) -> ExprResolution {
    Ok(Expr::RowCompare(Box::new(crate::sql::ast::RowComparison {
        left: comparison
            .left
            .iter()
            .map(|field| resolve_exists_expr(context, field))
            .collect::<Result<_, _>>()?,
        op: comparison.op,
        right: comparison
            .right
            .iter()
            .map(|field| resolve_exists_expr(context, field))
            .collect::<Result<_, _>>()?,
    })))
}

fn resolve_binary_exists_expr(
    context: &ExistsResolutionContext<'_>,
    left: &Expr,
    op: &crate::sql::ast::BinaryOp,
    right: &Expr,
) -> ExprResolution {
    Ok(Expr::Binary {
        left: Box::new(resolve_exists_expr(context, left)?),
        op: op.clone(),
        right: Box::new(resolve_exists_expr(context, right)?),
    })
}

fn resolve_is_null_exists_expr(
    context: &ExistsResolutionContext<'_>,
    expr: &Expr,
    negated: bool,
) -> ExprResolution {
    Ok(Expr::IsNull {
        expr: Box::new(resolve_exists_expr(context, expr)?),
        negated,
    })
}

fn resolve_in_list_exists_expr(
    context: &ExistsResolutionContext<'_>,
    expr: &Expr,
    values: &[Expr],
    negated: bool,
) -> ExprResolution {
    let expr = resolve_exists_expr(context, expr)?;
    let mut resolved_values = Vec::with_capacity(values.len());
    for value in values {
        resolved_values.push(resolve_exists_expr(context, value)?);
    }
    Ok(Expr::InList {
        expr: Box::new(expr),
        values: resolved_values,
        negated,
    })
}

fn resolve_not_exists_expr(context: &ExistsResolutionContext<'_>, expr: &Expr) -> ExprResolution {
    Ok(Expr::Not {
        expr: Box::new(resolve_exists_expr(context, expr)?),
    })
}

fn resolve_cast_exists_expr(
    context: &ExistsResolutionContext<'_>,
    expr: &Expr,
    data_type: &crate::types::DataType,
    source_type: Option<&crate::types::DataType>,
    identity: crate::sql::ast::CastIdentity,
) -> ExprResolution {
    Ok(Expr::Cast {
        expr: Box::new(resolve_exists_expr(context, expr)?),
        data_type: data_type.clone(),
        source_type: source_type.cloned(),
        identity,
    })
}

pub(super) fn build_exists_logical_plan(
    context: &ExistsResolutionContext<'_>,
    statement: &crate::sql::ast::ParsedStatement,
) -> Result<LogicalPlan, QueryError> {
    let (outer_fields, _field_memory) = exists_binding::outer_fields(context)?;
    build_exists_logical_plan_with_fields(context, statement, &outer_fields)
}

fn statement_binding_context(
    cassie: &Cassie,
    session: Option<&CassieSession>,
) -> cassie_binder::BindingContext {
    let database = session
        .and_then(CassieSession::current_database)
        .unwrap_or(cassie.default_database.as_str())
        .to_string();
    let search_path = session.map_or_else(
        || vec![crate::catalog::DEFAULT_SCHEMA.to_string()],
        |session| cassie.binding_search_path(session),
    );
    let context = if cassie.database_catalog_enforced() {
        cassie_binder::BindingContext::scoped(database, search_path)
    } else {
        cassie_binder::BindingContext::unscoped(database, search_path)
    };
    context
        .with_unqualified_database(cassie.default_database.clone())
        .with_temporal_session(session.and_then(CassieSession::binding_temporal_session))
}

fn exists_binding_context(context: &ExistsResolutionContext<'_>) -> cassie_binder::BindingContext {
    context.binding_context.map_or_else(
        || statement_binding_context(context.cassie, context.session),
        Clone::clone,
    )
}

pub(super) fn build_logical_plan(
    catalog: &crate::catalog::Catalog,
    statement: &crate::sql::ast::ParsedStatement,
) -> Result<LogicalPlan, QueryError> {
    let mut plan = crate::planner::logical::plan(&crate::sql::binder::BoundStatement {
        statement: statement.clone(),
        indexes: Vec::new(),
    })
    .map_err(|error| QueryError::General(error.to_string()))?;
    crate::planner::logical::rewrite_reserved_id_references(&mut plan, catalog);

    if plan.command.is_some() {
        return Err(QueryError::General(
            "CTE statements cannot include command statements".into(),
        ));
    }

    Ok(plan)
}

pub(super) fn build_logical_plan_in_session(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &crate::sql::ast::ParsedStatement,
) -> Result<LogicalPlan, QueryError> {
    let context = statement_binding_context(cassie, session);
    build_logical_plan_in_context(cassie, &context, statement)
}

pub(super) fn build_logical_plan_in_context(
    cassie: &Cassie,
    context: &cassie_binder::BindingContext,
    statement: &crate::sql::ast::ParsedStatement,
) -> Result<LogicalPlan, QueryError> {
    let bound = crate::sql::binder::bind_with_context(statement.clone(), &cassie.catalog, context)
        .map_err(|error| QueryError::General(error.to_string()))?;
    let mut plan = crate::planner::logical::plan(&bound)
        .map_err(|error| QueryError::General(error.to_string()))?;
    crate::planner::logical::rewrite_reserved_id_references(&mut plan, &cassie.catalog);

    if plan.command.is_some() {
        return Err(QueryError::General(
            "CTE statements cannot include command statements".into(),
        ));
    }

    Ok(plan)
}

pub(super) fn check_timeout(controls: &QueryExecutionControls) -> Result<(), QueryError> {
    if controls.is_canceled() {
        return Err(QueryError::General("query canceled".to_string()));
    }
    if controls.is_timed_out() {
        return Err(QueryError::General("query timeout exceeded".to_string()));
    }

    Ok(())
}

pub(super) fn ensure_query_memory_budget(
    controls: &QueryExecutionControls,
    batches: &[batch::Batch],
) -> Result<cassie_runtime::controls::QueryMemoryReservation, QueryError> {
    let bytes = estimate_batch_bytes(batches);
    controls
        .reserve_query_memory(bytes)
        .map_err(QueryError::from)
}

pub(super) fn reserve_projection_output_before_building(
    controls: &QueryExecutionControls,
    batches: &[batch::Batch],
    projection: &[SelectItem],
) -> Result<cassie_runtime::controls::QueryMemoryReservation, QueryError> {
    let row_count = batches.iter().map(Vec::len).sum::<usize>();
    let baseline = estimate_batch_bytes(batches).max(row_count.saturating_mul(64));
    let expansion = projection
        .iter()
        .map(select_item_expansion_weight)
        .max()
        .unwrap_or(1)
        .max(1);
    let bytes = cassie_runtime::memory::retained::add(
        baseline.saturating_mul(expansion),
        projection_memory::state_bytes(batches, projection, controls)?,
    )?;
    controls
        .reserve_query_memory(bytes)
        .map_err(QueryError::from)
}

#[path = "projection_memory.rs"]
mod projection_memory;
pub(super) use projection_memory::streamed_copy_state_bytes;

fn select_item_expansion_weight(item: &SelectItem) -> usize {
    match item {
        SelectItem::Wildcard | SelectItem::Column { .. } => 1,
        SelectItem::Function { function, .. } => function
            .args
            .iter()
            .map(expression_expansion_weight)
            .sum::<usize>()
            .max(1),
        SelectItem::Expr { expr, .. } => expression_expansion_weight(expr),
        SelectItem::WindowFunction { function, .. } => function
            .args
            .iter()
            .chain(function.filter.as_deref())
            .chain(&function.partition_by)
            .chain(function.order_by.iter().map(|order| &order.expr))
            .map(expression_expansion_weight)
            .sum::<usize>()
            .max(1),
    }
}

fn expression_expansion_weight(expr: &Expr) -> usize {
    match expr {
        Expr::Case {
            operand,
            branches,
            else_expr,
        } => operand
            .as_ref()
            .map_or(0, |expr| expression_expansion_weight(expr))
            .saturating_add(
                branches
                    .iter()
                    .map(|(when, then)| {
                        expression_expansion_weight(when)
                            .saturating_add(expression_expansion_weight(then))
                    })
                    .sum::<usize>(),
            )
            .saturating_add(
                else_expr
                    .as_ref()
                    .map_or(0, |expr| expression_expansion_weight(expr)),
            ),
        Expr::RowCompare(comparison) => comparison
            .left
            .iter()
            .chain(&comparison.right)
            .map(expression_expansion_weight)
            .sum(),
        Expr::Function(function) => function
            .args
            .iter()
            .map(expression_expansion_weight)
            .sum::<usize>()
            .max(1),
        Expr::ArraySubscript { array, subscripts } => {
            subscripts
                .iter()
                .fold(expression_expansion_weight(array), |weight, subscript| {
                    let bounds = match subscript {
                        crate::sql::ast::ArraySubscript::Index(index) => {
                            expression_expansion_weight(index)
                        }
                        crate::sql::ast::ArraySubscript::Slice { lower, upper } => lower
                            .iter()
                            .chain(upper.iter())
                            .map(expression_expansion_weight)
                            .sum(),
                    };
                    weight.saturating_add(bounds)
                })
        }
        Expr::Binary { left, right, .. } => {
            expression_expansion_weight(left).saturating_add(expression_expansion_weight(right))
        }
        Expr::Cast {
            expr,
            data_type:
                crate::types::DataType::Char {
                    length: Some(width),
                },
            ..
        } => expression_expansion_weight(expr)
            .saturating_add(usize::try_from(*width).unwrap_or(usize::MAX)),
        Expr::IsNull { expr, .. }
        | Expr::TruthTest { expr, .. }
        | Expr::Not { expr }
        | Expr::Cast { expr, .. }
        | Expr::Collate { expr, .. }
        | Expr::UnaryNumeric { expr, .. }
        | Expr::IntegerNegate { expr, .. } => expression_expansion_weight(expr),
        Expr::InList { expr, values, .. } => values
            .iter()
            .fold(expression_expansion_weight(expr), |weight, value| {
                weight.saturating_add(expression_expansion_weight(value))
            }),
        Expr::Between {
            expr, low, high, ..
        }
        | Expr::Like {
            expr,
            pattern: low,
            escape: high,
            ..
        } => expression_expansion_weight(expr)
            .saturating_add(expression_expansion_weight(low))
            .saturating_add(expression_expansion_weight(high)),
        Expr::Column(_)
        | Expr::Exists(_)
        | Expr::Subquery(_)
        | Expr::Param(_)
        | Expr::StringLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::IntegerLiteral(_)
        | Expr::NumericLiteral(_)
        | Expr::BoolLiteral(_)
        | Expr::Null => 1,
    }
}

pub(super) fn estimate_batch_bytes(batches: &[batch::Batch]) -> usize {
    batches
        .iter()
        .flat_map(|batch| batch.iter())
        .flat_map(batch::BatchRow::entries)
        // The entries' retained bytes, sized structurally rather than by
        // serializing every row.
        .map(|(name, value)| {
            std::mem::size_of::<(String, Value)>()
                .saturating_add(name.capacity())
                .saturating_add(
                    cassie_core::request::accounted::retained::value_clone_bytes(value)
                        .unwrap_or(usize::MAX),
                )
        })
        .fold(0_usize, usize::saturating_add)
        .saturating_add(batch::row_type_bytes(batches.iter().flatten()))
}
