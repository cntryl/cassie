use super::{
    batch, catalog, check_timeout, combine_rows, execute_query_source_in_scope, filter,
    qualify_row, row_lookup_columns, scan, source_contains_lateral, Batch, BatchRow, CteContext,
    Expr, JoinKind, LogicalPlan, QueryError, QuerySource, SourceExecution, SourceExecutionEnv,
    SourceRowScope, Value,
};
use crate::app::CassieSession;
#[cfg(test)]
use crate::sql::ast::BinaryOp;
#[cfg(test)]
use crate::sql::numeric_comparison::NumericComparisonDomain;
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::request::ExplainPhase;
use std::sync::Arc;

use super::super::subquery_runs::Subqueries;
#[cfg(test)]
use super::execute_query_source;

const VECTOR_TO_MERGE_SWITCH_PAIR: &str = "vectorized_join_to_merge_join";

#[path = "source_join/bounded.rs"]
mod bounded;
pub(in crate::executor::execution) use bounded::try_execute_indexed_owner_top_k;
pub(super) use bounded::PullLookup;
pub(in crate::executor::execution) use bounded::{
    excludes_anchor, selective_first_relation_rows, SelectedRows,
};
pub(super) use bounded::{
    indexed_join_chain_anchors, try_execute_indexed_join_chain, try_execute_selective_indexed_join,
};

#[path = "source_join/merge.rs"]
mod merge;

#[path = "source_join/accounting.rs"]
mod accounting;

#[path = "source_join/expression_keys.rs"]
mod expression_keys;
use expression_keys::Candidates;

#[path = "source_join/lateral_rows.rs"]
mod lateral_rows;

#[path = "source_join/kernels.rs"]
mod kernels;

#[path = "source_join/inputs.rs"]
mod inputs;
pub(in crate::executor::execution) use inputs::indexes_that_can_name_joined_rows;
pub(super) use inputs::{JoinInputs, MatchingKeys};

#[path = "source_join/sides.rs"]
mod sides;
use sides::{load_join_sides, rows_of_side};

#[path = "source_join/keys.rs"]
mod keys;
use keys::{
    column_belongs_to, equal_columns, merge_join_keys, row_join_key, row_join_key_with_nulls,
    EquiJoinKeys,
};

#[path = "source_join/typed.rs"]
mod typed;

#[path = "source_join/output.rs"]
mod output;

pub(super) use accounting::combined_row_bytes;
use accounting::JoinRows;
use kernels::{execute_nested_loop_join, execute_vectorized_join};
use output::finish_retained_join;

#[path = "source_join/retention.rs"]
mod retention;

use retention::{JoinResult, JoinRetentionContext, JoinRetentionPhase, PendingJoinDiagnostic};

#[cfg(test)]
#[path = "source_join/test_support.rs"]
mod test_support;

#[cfg(test)]
#[path = "source_join/active_controls_tests.rs"]
mod active_controls_tests;

#[cfg(test)]
#[path = "source_join/retention_tests.rs"]
mod retention_tests;

#[cfg(test)]
#[path = "source_join/handoff_tests.rs"]
mod handoff_tests;

#[cfg(test)]
#[path = "source_join/retained_output_tests.rs"]
mod retained_output_tests;

#[cfg(test)]
#[path = "source_join/spill_fallback_tests.rs"]
mod spill_fallback_tests;

#[derive(Clone, Copy)]
pub(super) struct JoinExecutionSpec<'a> {
    pub(super) source: &'a QuerySource,
    pub(super) left: &'a QuerySource,
    pub(super) right: &'a QuerySource,
    pub(super) kind: JoinKind,
    pub(super) on: &'a Expr,
    pub(super) scope: SourceRowScope<'a>,
    pub(super) row_budget: Option<usize>,
    pub(super) traversal: cassie_storage::adapter::RowTraversal<'static>,
}

pub(in crate::executor::execution) fn authoritative_fact_join_eligible(
    cassie: &super::Cassie,
    session: Option<&CassieSession>,
    plan: &LogicalPlan,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<bool, QueryError> {
    let QuerySource::Join {
        left,
        right,
        kind,
        on,
        ..
    } = &plan.source
    else {
        return Ok(false);
    };
    let user_functions = std::collections::HashMap::new();
    let env = SourceExecutionEnv {
        cassie,
        session,
        binding_context: None,
        user_functions: &user_functions,
        params,
        parameter_type_oids: &[],
        controls,
        columns: None,
    };
    let spec = JoinExecutionSpec {
        source: &plan.source,
        left,
        right,
        kind: *kind,
        on,
        scope: SourceRowScope::default(),
        row_budget: super::source_rows::source_row_budget(plan, controls.max_result_rows),
        traversal: super::source_traversal(plan),
    };
    typed::authoritative_fact_join_eligible(&env, spec, &CteContext::new())
}

pub(super) fn execute_join_source<'a>(
    env: &'a SourceExecutionEnv<'a>,
    spec: JoinExecutionSpec<'a>,
    cte_context: &'a mut CteContext,
) -> SourceExecution {
    if spec.row_budget == Some(0) {
        return finish_retained_join(env, JoinResult::empty(env)?);
    }

    // A RIGHT or FULL join cannot be driven from its left rows: the right side is the
    // preserved side and PostgreSQL forbids it from reading the left side, so it runs once as
    // an ordinary input even when it is a set-returning source.
    let lateral = source_contains_lateral(spec.right)
        && !matches!(spec.kind, JoinKind::Right | JoinKind::Full);
    let columns = env
        .columns
        .map(|columns| columns.for_join(spec.on, lateral.then_some(spec.right)));
    let env = &SourceExecutionEnv {
        columns: columns.as_ref(),
        ..*env
    };
    let prefer_left_window = !lateral && bounded::has_large_left_join_build(env, &spec);
    let reads_named_rows = match spec.scope.inputs {
        Some(inputs) => inputs.name_rows_of(env, spec.source, spec.scope.keys)?,
        None => false,
    };
    if !lateral && !reads_named_rows {
        if let Some(joined) = bounded::try_execute_indexed_bounded_inner_join(env, &spec)? {
            return finish_retained_join(env, joined);
        }
        if let Some(joined) =
            bounded::try_execute_streaming_bounded_inner_join(env, &spec, cte_context)?
        {
            return finish_retained_join(env, joined);
        }
        if prefer_left_window {
            if let Some(joined) =
                bounded::try_execute_limited_integer_left_join(env, &spec, cte_context)?
            {
                return finish_retained_join(env, joined);
            }
        }
        if let Some(joined) = typed::try_execute_authoritative_fact_join(
            env,
            &spec,
            cte_context,
            &JoinRetentionContext::default(),
        )? {
            return finish_retained_join(env, joined);
        }
    }

    match execute_materialized_join_source(env, spec, cte_context, lateral) {
        Err(error)
            if !lateral
                && !prefer_left_window
                && matches!(spec.kind, JoinKind::Left)
                && bounded::is_temp_budget_error(&error) =>
        {
            // The loaded kernel and its reservations have retired before this retry.
            if let Some(joined) =
                bounded::try_execute_limited_integer_left_join(env, &spec, cte_context)?
            {
                return finish_retained_join(env, joined);
            }
            Err(error)
        }
        result => result,
    }
}

fn execute_materialized_join_source(
    env: &SourceExecutionEnv<'_>,
    spec: JoinExecutionSpec<'_>,
    cte_context: &mut CteContext,
    lateral: bool,
) -> SourceExecution {
    let on_search = super::source_search_context::join_condition_context(
        env,
        spec.source,
        spec.on,
        cte_context,
    )?;
    if lateral {
        let left_row_budget = if matches!(spec.kind, JoinKind::Left | JoinKind::Cross) {
            spec.row_budget
        } else {
            None
        };
        let rows = rows_of_side(env, &spec, spec.left, spec.scope.keys)?;
        let (left_batches, _left_text) = execute_query_source_in_scope(
            env,
            spec.left,
            cte_context,
            true,
            spec.scope,
            left_row_budget,
            rows.traversal(),
        )?;
        let search = on_search.as_ref();
        return execute_lateral_join(env, &spec, cte_context, left_batches, search);
    }
    let left_template = super::source_shape::null_row(env, spec.left, cte_context)?;
    let right_template = super::source_shape::null_row(env, spec.right, cte_context)?;
    let left_lookup_columns = row_lookup_columns(std::slice::from_ref(&left_template));
    let right_lookup_columns = row_lookup_columns(std::slice::from_ref(&right_template));
    let ((left_rows, _left_memory), (right_rows, _right_memory)) = load_join_sides(
        env,
        &spec,
        cte_context,
        (&left_lookup_columns, &right_lookup_columns),
    )?;

    let outer_scope = owned_predicate_scope(env, spec.scope.enclosing)?;
    let subqueries = Subqueries::of(spec.source, [spec.on]);
    let joined = execute_loaded_join(
        env,
        JoinRowsSpec {
            kind: spec.kind,
            predicate_context: Some(JoinPredicateContext {
                subqueries: &subqueries,
                ctes: cte_context,
                outer_scope: outer_scope.as_ref(),
                search: on_search.as_ref(),
                calls_readers: calls_readers(env, spec.on),
            }),
            sources: Some((spec.left, spec.right)),
            on: spec.on,
            left_rows: &left_rows,
            right_rows: &right_rows,
            left_template: &left_template,
            right_template: &right_template,
            row_budget: spec.row_budget,
        },
        &left_lookup_columns,
        &right_lookup_columns,
    )?;
    finish_retained_join(env, joined)
}

fn execute_loaded_join(
    env: &SourceExecutionEnv<'_>,
    spec: JoinRowsSpec<'_>,
    left_lookup_columns: &[String],
    right_lookup_columns: &[String],
) -> Result<JoinResult, QueryError> {
    env.controls.with_explain_phase(
        ExplainPhase::JoinExecute,
        spec.left_rows.len().checked_add(spec.right_rows.len()),
        || {
            execute_loaded_join_with_replacement_probe(
                env,
                spec,
                left_lookup_columns,
                right_lookup_columns,
                || {},
            )
        },
    )
}

fn execute_loaded_join_with_replacement_probe(
    env: &SourceExecutionEnv<'_>,
    spec: JoinRowsSpec<'_>,
    left_lookup_columns: &[String],
    right_lookup_columns: &[String],
    replacement_probe: impl FnOnce(),
) -> Result<JoinResult, QueryError> {
    execute_loaded_join_with_context(
        env,
        spec,
        left_lookup_columns,
        right_lookup_columns,
        replacement_probe,
        &JoinRetentionContext::default(),
    )
}

fn execute_loaded_join_with_context(
    env: &SourceExecutionEnv<'_>,
    spec: JoinRowsSpec<'_>,
    left_lookup_columns: &[String],
    right_lookup_columns: &[String],
    replacement_probe: impl FnOnce(),
    retention: &JoinRetentionContext<'_>,
) -> Result<JoinResult, QueryError> {
    let mut equal = equal_columns(spec.on, left_lookup_columns, right_lookup_columns);
    if matches!(spec.kind, JoinKind::Cross) || equal.keys.is_empty() {
        let lookups = (left_lookup_columns, right_lookup_columns);
        let candidates = Candidates::of(env, &spec, lookups)?;
        return execute_nested_loop_join(env, spec, retention, candidates.as_ref());
    }
    let (left, right) = (spec.left_rows, spec.right_rows);
    keys::convert_mixed_temporal(&mut equal.keys, left, right, env.controls);
    let joined = match equal.keys.as_slice() {
        [keys] if !equal.has_other_conditions => {
            let VectorizedJoinOutcome { action, joined } = execute_vectorized_join(
                env,
                VectorizedJoinSpec {
                    kind: spec.kind,
                    sources: spec.sources,
                    keys,
                    left_rows: spec.left_rows,
                    right_rows: spec.right_rows,
                    right_template: spec.right_template,
                    row_budget: spec.row_budget,
                },
                retention,
            )?;
            match action {
                VectorizedJoinAction::Executed => {
                    joined.expect("executed vectorized join carries its result")
                }
                VectorizedJoinAction::Fallback => {
                    debug_assert!(joined.is_none());
                    merge::execute_merge_join_with_context(
                        env,
                        &equal.keys,
                        spec,
                        || {},
                        retention,
                    )?
                }
                VectorizedJoinAction::SwitchToMerge(state) => {
                    debug_assert!(joined.is_none());
                    match merge::execute_merge_join_with_context(
                        env,
                        &equal.keys,
                        spec,
                        replacement_probe,
                        retention,
                    ) {
                        Ok(rows) => rows.with_switch(state),
                        Err(error) => {
                            env.cassie.runtime.record_runtime_operator_switch_fallback(
                                VECTOR_TO_MERGE_SWITCH_PAIR,
                                "replacement_failed",
                                &state,
                            );
                            return Err(error);
                        }
                    }
                }
            }
        }
        keys => merge::execute_merge_join_with_context(env, keys, spec, || {}, retention)?,
    };
    Ok(joined)
}

pub(super) type LateralScopes = (Option<Arc<BatchRow>>, Option<Arc<BatchRow>>);

/// The enclosing row that the `ON` of a lateral join in `scope` reads, and the
/// one that its right side reads.
pub(super) fn lateral_scopes(
    env: &SourceExecutionEnv<'_>,
    scope: SourceRowScope<'_>,
) -> Result<LateralScopes, QueryError> {
    // Inside a correlated subquery the `ON` may read the enclosing row, exactly as the
    // `WHERE` does once the source rows carry their outer scope.
    let outer_scope = owned_predicate_scope(env, scope.enclosing)?;
    let preceding_scope = if scope.preceding.is_some() {
        owned_predicate_scope(env, scope.preceding)?
    } else {
        outer_scope.clone()
    };
    Ok((outer_scope, preceding_scope))
}

fn execute_lateral_join<'a>(
    env: &'a SourceExecutionEnv<'a>,
    spec: &'a JoinExecutionSpec<'a>,
    cte_context: &'a mut CteContext,
    left_batches: Vec<Batch>,
    on_search: Option<&'a filter::SearchContext>,
) -> SourceExecution {
    let (left_rows, _left_memory) =
        prepare_join_rows(env, left_batches, ExplainPhase::JoinPrepareLeft)?;
    let mut joined = JoinRows::for_join(env)?;
    let retention = JoinRetentionContext::default();
    let mut matched_rows = 0usize;
    let output_budget = spec.row_budget.unwrap_or(usize::MAX);
    let right_template = super::source_shape::null_row(env, spec.right, cte_context)?;
    let (outer_scope, preceding_scope) = lateral_scopes(env, spec.scope)?;

    let subqueries = Subqueries::of(spec.source, [spec.on]);
    let calls_readers = calls_readers(env, spec.on);
    let statement = lateral_rows::statement(spec.right);
    let runs = Subqueries::of(spec.left, []).and_statements(&statement);
    let mut once = statement.as_ref().map(|statement| (&runs, statement));
    'left: for left_row in &left_rows {
        check_timeout(env.controls)?;
        if matches!(spec.kind, JoinKind::Inner | JoinKind::Left)
            && !left_terms_pass(
                env,
                (spec.source, &*cte_context),
                (left_row, outer_scope.as_ref()),
                &right_template,
                spec.on,
            )?
        {
            // No right row can satisfy a failed preserved-side conjunct: an inner join drops
            // the row and a left join null-extends it, both without expanding the right side.
            if matches!(spec.kind, JoinKind::Left) {
                push_null_extended_row(env, &mut joined, left_row, &right_template)?;
                if joined.len() >= output_budget {
                    break;
                }
            }
            continue;
        }
        let right_budget = matches!(spec.kind, JoinKind::Cross)
            .then_some(output_budget.saturating_sub(joined.len()));
        let preceding;
        let left_scope = if let Some(parent) = &preceding_scope {
            preceding = super::source_rows::clone_outer_row(left_row, env.controls)?
                .with_outer_scope(Arc::clone(parent));
            &preceding
        } else {
            left_row
        };
        let known = lateral_rows::rows(env, cte_context, &mut once, left_scope, &right_template)?;
        let (right_rows, _right_memory) = if let Some(known) = known {
            known
        } else {
            let scope = SourceRowScope {
                preceding: Some(left_scope),
                ..spec.scope
            };
            lateral_rows::rows_of_one(env, spec, cte_context, scope, right_budget)?
        };
        let mut matched = false;
        for right_row in &right_rows {
            check_timeout(env.controls)?;
            let accepted = joined.try_push_combined(left_row, right_row, |rows| {
                retention.before(JoinRetentionPhase::NestedOutput)?;
                check_timeout(env.controls)?;
                let mut combined = rows.combine(&[left_row, right_row]);
                let context = Some(JoinPredicateContext {
                    subqueries: &subqueries,
                    ctes: cte_context,
                    outer_scope: outer_scope.as_ref(),
                    search: on_search,
                    calls_readers,
                });
                let passes = matches!(spec.kind, JoinKind::Cross)
                    || evaluate_scoped_join_on(env, context, &mut combined, spec.on)?;
                Ok(passes.then_some(combined))
            })?;
            if accepted {
                matched = true;
                matched_rows += 1;
                if joined.len() >= output_budget {
                    break 'left;
                }
            }
        }

        if !matched && matches!(spec.kind, JoinKind::Left | JoinKind::Full) {
            push_null_extended_row(env, &mut joined, left_row, &right_template)?;
            if joined.len() >= output_budget {
                break;
            }
        }
    }

    finish_retained_join(
        env,
        JoinResult::new(
            joined,
            PendingJoinDiagnostic::Scalar {
                operator: "nested_loop",
                left_rows: left_rows.len(),
                right_rows: 0,
                matched_rows,
            },
        ),
    )
}

fn push_null_extended_row(
    env: &SourceExecutionEnv<'_>,
    joined: &mut JoinRows,
    left_row: &BatchRow,
    right_template: &BatchRow,
) -> Result<(), QueryError> {
    joined.try_push_combined(left_row, right_template, |rows| {
        check_timeout(env.controls)?;
        Ok(Some(rows.combine(&[left_row, right_template])))
    })?;
    Ok(())
}

#[derive(Clone, Copy)]
struct JoinPredicateContext<'a> {
    subqueries: &'a Subqueries<'a>,
    ctes: &'a CteContext,
    outer_scope: Option<&'a Arc<BatchRow>>,
    /// The search settings of the columns that the condition searches.
    search: Option<&'a filter::SearchContext>,
    /// Whether the condition calls a function that reads a table.
    calls_readers: bool,
}

fn owned_predicate_scope(
    env: &SourceExecutionEnv<'_>,
    outer: Option<&BatchRow>,
) -> Result<Option<Arc<BatchRow>>, QueryError> {
    outer
        .map(|row| super::source_rows::clone_outer_row(row, env.controls).map(Arc::new))
        .transpose()
}

fn calls_readers(env: &SourceExecutionEnv<'_>, on: &Expr) -> bool {
    filter::expression_contains_routine_subquery(on, env.user_functions)
}

fn evaluate_scoped_join_on(
    env: &SourceExecutionEnv<'_>,
    context: Option<JoinPredicateContext<'_>>,
    row: &mut BatchRow,
    on: &Expr,
) -> Result<bool, QueryError> {
    row.set_outer_scope(context.and_then(|context| context.outer_scope.cloned()));
    let result = evaluate_join_on(env, context, row, on);
    row.set_outer_scope(None);
    result
}

/// Attaches the enclosing row of a correlated subquery, when there is one.
fn scoped(row: BatchRow, outer: Option<&Arc<BatchRow>>) -> BatchRow {
    match outer {
        Some(outer) => row.with_outer_scope(Arc::clone(outer)),
        None => row,
    }
}

/// Whether the row declares `name` itself. Unlike `get`, a qualified name does not fall back to
/// its bare column, so generated sources whose columns are named `column1` never shadow the
/// preserved side.
fn declares(row: &BatchRow, name: &str) -> bool {
    row.entries().iter().any(|(key, _)| key == name)
        || row.aliases().iter().any(|(alias, _)| alias == name)
}

/// Evaluates the `ON` conjuncts that read only preserved-side columns before the lateral right
/// side is expanded for `left`. Anything that is not a plain, side-effect-free left-only term is
/// left to the ordinary post-join evaluation, so this can only skip rows the join would drop.
pub(super) fn left_terms_pass(
    env: &SourceExecutionEnv<'_>,
    context: (&QuerySource, &CteContext),
    (left, outer): (&BatchRow, Option<&Arc<BatchRow>>),
    right_template: &BatchRow,
    on: &Expr,
) -> Result<bool, QueryError> {
    let mut terms = Vec::new();
    crate::planner::lateral_filter::conjuncts(on, &mut terms);
    let mut probe: Option<BatchRow> = None;
    for term in terms {
        let mut names = Vec::new();
        if !crate::planner::lateral_filter::simple_columns(term, &mut names)
            || names.is_empty()
            || !names.iter().all(|name| {
                (left.get(name).is_some() || outer.is_some_and(|row| row.get(name).is_some()))
                    && !declares(right_template, name)
            })
        {
            continue;
        }
        if probe.is_none() {
            probe = Some(scoped(combine_rows(left, right_template)?, outer));
        }
        let row = probe.as_ref().expect("combined probe row");
        let passes = evaluate_join_on(
            env,
            Some(JoinPredicateContext {
                subqueries: &Subqueries::of(context.0, []),
                ctes: context.1,
                outer_scope: None,
                search: None,
                calls_readers: false,
            }),
            row,
            term,
        )?;
        if !passes {
            return Ok(false);
        }
    }
    Ok(true)
}

/// An accepted pull lookup has only a column equality and needs no subquery scope.
pub(super) fn evaluate_pulled_equality(
    env: &SourceExecutionEnv<'_>,
    row: &BatchRow,
    on: &Expr,
) -> Result<bool, QueryError> {
    check_timeout(env.controls)?;
    evaluate_join_on(env, None, row, on)
}

fn evaluate_join_on(
    env: &SourceExecutionEnv<'_>,
    context: Option<JoinPredicateContext<'_>>,
    row: &BatchRow,
    on: &Expr,
) -> Result<bool, QueryError> {
    if super::super::exists_correlated::contains_exists(on)
        || context.is_some_and(|context| context.calls_readers)
    {
        let context = context.ok_or_else(|| {
            QueryError::General("correlated JOIN predicate requires its source scope".into())
        })?;
        return match super::super::exists_phase::evaluate(
            env,
            context.ctes,
            context.subqueries,
            row,
            on,
            context.search,
        )? {
            Value::Bool(value) => Ok(value),
            Value::Null => Ok(false),
            _ => Err(QueryError::General(
                "Boolean expression requires BOOLEAN or SQL NULL".into(),
            )),
        };
    }
    filter::eval_scalar(
        row,
        on,
        env.params,
        context.and_then(|context| context.search),
        env.user_functions,
        None,
        env.session,
    )?
    .is_true()
}

#[derive(Clone, Copy)]
struct JoinRowsSpec<'a> {
    kind: JoinKind,
    predicate_context: Option<JoinPredicateContext<'a>>,
    sources: Option<(&'a QuerySource, &'a QuerySource)>,
    on: &'a Expr,
    left_rows: &'a [BatchRow],
    right_rows: &'a [BatchRow],
    left_template: &'a BatchRow,
    right_template: &'a BatchRow,
    row_budget: Option<usize>,
}

fn collection_join_columns(env: &SourceExecutionEnv<'_>, collection: &str) -> Option<Vec<String>> {
    let mut columns = vec![crate::types::row_identity::LEGACY_ID_COLUMN.to_string()];
    columns.extend(collection_scan_fields(env, collection)?);
    Some(qualify_column_names(columns, collection))
}

fn collection_scan_fields(env: &SourceExecutionEnv<'_>, collection: &str) -> Option<Vec<String>> {
    Some(
        env.cassie
            .catalog
            .get_schema(collection)?
            .fields
            .into_iter()
            .map(|field| field.name)
            .collect(),
    )
}

fn qualify_column_names(columns: Vec<String>, qualifier: &str) -> Vec<String> {
    let qualifiers = crate::catalog::qualifier_variants(qualifier);
    let mut out = Vec::with_capacity(columns.len() * (qualifiers.len() + 1));
    for column in columns {
        out.push(column.clone());
        for qualifier in &qualifiers {
            out.push(format!("{qualifier}.{column}"));
        }
    }
    out
}

fn join_field_for_collection(key: &str, collection: &str) -> Option<String> {
    let key_lower = key.to_ascii_lowercase();
    for qualifier in crate::catalog::qualifier_variants(collection) {
        let prefix = format!("{qualifier}.");
        if key_lower.starts_with(&prefix) {
            return Some(key[prefix.len()..].to_string());
        }
    }
    (!key.contains('.')).then(|| key.to_string())
}

#[derive(Clone, Copy)]
struct VectorizedJoinSpec<'a> {
    kind: JoinKind,
    sources: Option<(&'a QuerySource, &'a QuerySource)>,
    keys: &'a EquiJoinKeys,
    left_rows: &'a [BatchRow],
    right_rows: &'a [BatchRow],
    right_template: &'a BatchRow,
    row_budget: Option<usize>,
}

enum VectorizedJoinAction {
    Executed,
    Fallback,
    SwitchToMerge(String),
}

struct VectorizedJoinOutcome {
    action: VectorizedJoinAction,
    joined: Option<JoinResult>,
}

impl VectorizedJoinOutcome {
    fn executed(joined: JoinResult) -> Self {
        Self {
            action: VectorizedJoinAction::Executed,
            joined: Some(joined),
        }
    }

    fn fallback() -> Self {
        Self {
            action: VectorizedJoinAction::Fallback,
            joined: None,
        }
    }

    fn switch_to_merge(state: String) -> Self {
        Self {
            action: VectorizedJoinAction::SwitchToMerge(state),
            joined: None,
        }
    }
}

enum VectorizedJoinSelection {
    Execute(usize),
    Fallback,
    SwitchToMerge(String),
}

fn estimate_vectorized_join_bytes(left_rows: usize, right_rows: usize) -> usize {
    left_rows
        .saturating_add(right_rows)
        .saturating_mul(std::mem::size_of::<BatchRow>().max(512))
}

/// Admit both the complete input bodies and old/new row-slot overlap before flattening.
fn prepare_join_rows(
    env: &SourceExecutionEnv<'_>,
    batches: Vec<Batch>,
    phase: ExplainPhase,
) -> Result<(Vec<BatchRow>, QueryMemoryReservation), QueryError> {
    let input = env.controls.explain_input_rows(&batches);
    env.controls
        .with_explain_phase(phase, input, || flatten_join_rows(env, batches))
}

fn flatten_join_rows(
    env: &SourceExecutionEnv<'_>,
    batches: Vec<Batch>,
) -> Result<(Vec<BatchRow>, QueryMemoryReservation), QueryError> {
    use cassie_runtime::memory::retained::{add, mul};
    use std::mem::size_of;

    check_timeout(env.controls)?;
    let mut batches = batches;
    // From here on the rows' own lease covers exactly what they hold, with a
    // slot for each of them.
    super::super::settle_batches(env.controls, &mut batches)?;
    if batches.len() <= 1 {
        let memory = env.controls.reserve_query_memory(0)?;
        return Ok((batches.pop().unwrap_or_default(), memory));
    }
    let row_count = batches
        .iter()
        .try_fold(0, |rows, batch| add(rows, batch.len()))?;
    let mut memory = env
        .controls
        .reserve_query_memory(mul(row_count, size_of::<BatchRow>())?)?;
    let mut rows = Vec::new();
    rows.try_reserve_exact(row_count).map_err(|error| {
        cassie_runtime::CassieError::ResourceLimit(format!(
            "unable to retain loaded join inputs: {error}"
        ))
    })?;
    for batch in batches {
        for row in batch {
            check_timeout(env.controls)?;
            rows.push(row);
        }
    }
    // The new list has replaced the slots that the lease covers.
    memory.shrink_to(0);
    check_timeout(env.controls)?;
    Ok((rows, memory))
}

fn vectorized_join_selection(
    env: &SourceExecutionEnv<'_>,
    kind: JoinKind,
    left_rows: &[BatchRow],
    right_rows: &[BatchRow],
) -> Result<VectorizedJoinSelection, QueryError> {
    let limits = env.cassie.runtime.limits();
    let batch_size = limits.vectorized_join_batch_size.max(1);
    if !limits.vectorized_joins_enabled {
        return Ok(VectorizedJoinSelection::Fallback);
    }
    if !matches!(kind, JoinKind::Inner | JoinKind::Left) {
        if limits.operator_switching_enabled.is_enabled() {
            env.cassie.runtime.record_runtime_operator_switch_skip(
                VECTOR_TO_MERGE_SWITCH_PAIR,
                "unsupported_join_type",
                "rows_emitted=0",
            );
        }
        env.cassie.runtime.record_vectorized_join_fallback(
            "unsupported_join_type",
            batch_size,
            false,
        );
        return Ok(VectorizedJoinSelection::Fallback);
    }

    let observed_rows = left_rows.len().saturating_add(right_rows.len());
    if limits.operator_switching_enabled.is_enabled()
        && observed_rows > limits.operator_switch_join_row_threshold
    {
        check_timeout(env.controls)?;
        let state = format!(
            "replay_left_rows={};replay_right_rows={};rows_emitted=0",
            left_rows.len(),
            right_rows.len()
        );
        return Ok(VectorizedJoinSelection::SwitchToMerge(state));
    }

    let estimated_bytes = estimate_vectorized_join_bytes(left_rows.len(), right_rows.len());
    if estimated_bytes > env.controls.query_memory_budget_bytes {
        if limits.operator_switching_enabled.is_enabled() {
            env.cassie.runtime.record_runtime_operator_switch_fallback(
                VECTOR_TO_MERGE_SWITCH_PAIR,
                "spill_budget_exceeded",
                "rows_emitted=0",
            );
        }
        env.cassie.runtime.record_vectorized_join_fallback(
            "spill_budget_exceeded",
            batch_size,
            true,
        );
        return Ok(VectorizedJoinSelection::Fallback);
    }

    Ok(VectorizedJoinSelection::Execute(batch_size))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_preserve_schema_qualified_key_orientation_with_shared_suffix_aliases() {
        // Arrange
        let on = Expr::Binary {
            left: Box::new(Expr::Column("b.records.x".to_string())),
            op: BinaryOp::Eq,
            right: Box::new(Expr::Column("a.records.y".to_string())),
        };
        let left = ["a.records.x", "a.records.y", "records.x", "records.y"].map(str::to_string);
        let right = ["b.records.x", "b.records.y", "records.x", "records.y"].map(str::to_string);

        // Act
        let keys = merge_join_keys(&on, &left, &right).expect("qualified join keys");

        // Assert
        assert_eq!(keys.left, "a.records.y");
        assert_eq!(keys.right, "b.records.x");
    }

    #[test]
    fn should_qualify_join_columns_with_suffix_variants() {
        // Arrange
        let columns = vec!["user_key".to_string()];

        // Act
        let qualified = qualify_column_names(columns, "postgres.public.users");

        // Assert
        assert!(qualified.contains(&"user_key".to_string()));
        assert!(qualified.contains(&"users.user_key".to_string()));
        assert!(qualified.contains(&"public.users.user_key".to_string()));
        assert!(qualified.contains(&"postgres.public.users.user_key".to_string()));
    }

    #[test]
    fn should_match_join_fields_for_local_qualified_names() {
        // Arrange
        let collection = "postgres.public.users";

        // Act
        let local = join_field_for_collection("users.user_key", collection);
        let schema_qualified = join_field_for_collection("public.users.user_key", collection);
        let canonical = join_field_for_collection("postgres.public.users.user_key", collection);

        // Assert
        assert_eq!(local.as_deref(), Some("user_key"));
        assert_eq!(schema_qualified.as_deref(), Some("user_key"));
        assert_eq!(canonical.as_deref(), Some("user_key"));
    }
}

#[cfg(test)]
#[path = "source_join/qualification_tests.rs"]
mod qualification_tests;

#[cfg(test)]
#[path = "source_join/numeric_admission_tests.rs"]
mod numeric_admission_tests;
