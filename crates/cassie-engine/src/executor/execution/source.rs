#[cfg(test)]
#[path = "source_json_keys_chunk_tests.rs"]
mod source_json_keys_chunk_tests;

#[path = "jsonpath_table.rs"]
mod jsonpath_table;
#[cfg(test)]
#[path = "source_pull_tests.rs"]
mod pull_tests;
#[path = "source_graph_table.rs"]
mod source_graph_table;
pub(crate) use source_graph_table::explain_graph_sources;
#[path = "source_graph_types.rs"]
mod source_graph_types;
#[path = "source_identify_object.rs"]
mod source_identify_object;
#[path = "source_json_elements.rs"]
mod source_json_elements;
#[path = "source_json_fragment.rs"]
mod source_json_fragment;
#[path = "source_json_record_fields.rs"]
mod source_json_record_fields;
#[path = "source_json_records.rs"]
mod source_json_records;
#[path = "source_json_table.rs"]
mod source_json_table;
#[path = "source_json_table_columns.rs"]
mod source_json_table_columns;
#[path = "source_options.rs"]
mod source_options;
#[path = "source_pull.rs"]
mod source_pull;
#[path = "source_search_context.rs"]
mod source_search_context;
pub(in crate::executor::execution) use source_search_context::{
    condition_settings, stored_table_context, WriteSearch,
};
#[path = "source_narrowing.rs"]
mod source_narrowing;
#[path = "source_series.rs"]
mod source_series;
#[path = "source_set_function.rs"]
pub(super) mod source_set_function;
#[path = "source_set_names.rs"]
mod source_set_names;
pub(super) use source_narrowing::narrow_cte;
#[path = "source_shortcuts.rs"]
mod source_shortcuts;
#[path = "source_table_function.rs"]
mod source_table_function;
#[path = "source_values.rs"]
mod source_values;
use super::index_read::named_rows::{rows_to_read, Reader, RowSelection};
use super::plan_inspection;
#[cfg(test)]
use super::reserve_projection_output_before_building;
use super::{
    aggregate, aggregate_accel, aggregate_exec, batch, catalog, check_timeout, deduce_text_fields,
    execute_plan_with_outer_row, filter, load_fulltext_index_options,
    plan_execution_env_with_parameter_oids, projection, resolve_exists_expr, row_signature, scan,
    settle_batches, sort, virtual_views, window_exec, AnalyzerConfig, Batch, BatchRow, Cassie,
    CassieSession, CteContext, ExistsResolutionContext, Expr, FunctionMeta, HashMap, HashSet,
    Instant, JoinKind, LogicalPlan, PlanExecutionEnv, QueryError, QuerySource, Value,
};
use crate::planner::physical::PhysicalPlan;
use cassie_runtime::controls::QueryExecutionControls;
pub(super) use source_values::scratch_bytes as values_scratch_bytes;
use std::sync::Arc;

#[path = "source_join.rs"]
mod source_join;
pub(super) use source_join::indexes_that_can_name_joined_rows;
pub(super) use source_join::{authoritative_fact_join_eligible, try_execute_indexed_owner_top_k};
pub(in crate::executor::execution) use source_join::{
    excludes_anchor, selective_first_relation_rows, SelectedRows,
};

#[path = "source_materialized_projection.rs"]
mod materialized_source;

#[path = "source_checkpoint.rs"]
mod source_checkpoint;
#[path = "source_collection.rs"]
mod source_collection;
#[path = "source_collection_pull.rs"]
mod source_collection_pull;

#[path = "source_shape.rs"]
mod source_shape;

pub(super) fn is_derived_search_source(source: &QuerySource) -> bool {
    matches!(
        source_shape::unaliased(source),
        QuerySource::Subquery { .. } | QuerySource::Cte(_)
    )
}

#[path = "source_view.rs"]
mod source_view;

#[path = "source_vector_exact.rs"]
mod source_vector_exact;

#[path = "source_table_sample.rs"]
mod source_table_sample;

#[path = "source_exists_projection.rs"]
mod exists_projection_phase;

#[path = "source_phases.rs"]
mod phases;
#[path = "source_projection.rs"]
mod source_projection;
use source_projection::apply_projection_phase;
#[path = "source_columns.rs"]
mod source_columns;
pub(super) use source_columns::SourceColumns;
#[path = "source_star_groups.rs"]
mod star_groups;

type SourceExecution = Result<(Vec<Batch>, Vec<String>), QueryError>;

#[derive(Clone, Copy)]
pub(super) struct SourceExecutionEnv<'a> {
    pub(super) cassie: &'a Cassie,
    pub(super) session: Option<&'a CassieSession>,
    pub(super) binding_context: Option<&'a cassie_binder::BindingContext>,
    pub(super) user_functions: &'a HashMap<String, FunctionMeta>,
    pub(super) params: &'a [Value],
    pub(super) parameter_type_oids: &'a [i32],
    pub(super) controls: &'a QueryExecutionControls,
    /// The base columns the running plan reads; `None` for whole rows.
    pub(super) columns: Option<&'a SourceColumns>,
}

impl<'a> SourceExecutionEnv<'a> {
    pub(super) fn plan_env(&self) -> PlanExecutionEnv<'a> {
        if let Some(context) = self.binding_context {
            super::plan_execution_env_with_binding_context(
                self.cassie,
                self.session,
                context,
                self.user_functions,
                self.params,
                self.parameter_type_oids,
                self.controls,
            )
        } else {
            plan_execution_env_with_parameter_oids(
                self.cassie,
                self.session,
                self.user_functions,
                self.params,
                self.parameter_type_oids,
                self.controls,
            )
        }
    }

    fn phase_env<'phase>(
        &self,
        search_context: Option<&'phase filter::SearchContext>,
    ) -> PhaseExecutionEnv<'phase>
    where
        'a: 'phase,
    {
        PhaseExecutionEnv {
            cassie: self.cassie,
            session: self.session,
            binding_context: self.binding_context,
            params: self.params,
            parameter_type_oids: self.parameter_type_oids,
            user_functions: self.user_functions,
            controls: self.controls,
            search_context,
        }
    }
}

pub(super) fn execute_query_source(
    env: &SourceExecutionEnv<'_>,
    source: &QuerySource,
    cte_context: &mut CteContext,
    qualify: bool,
    outer_row: Option<&BatchRow>,
    row_budget: Option<usize>,
) -> SourceExecution {
    execute_query_source_with_traversal(
        env,
        source,
        cte_context,
        qualify,
        outer_row,
        row_budget,
        cassie_storage::adapter::RowTraversal::from_limit(row_budget),
    )
}

pub(super) fn execute_query_source_with_traversal(
    env: &SourceExecutionEnv<'_>,
    source: &QuerySource,
    cte_context: &mut CteContext,
    qualify: bool,
    outer_row: Option<&BatchRow>,
    row_budget: Option<usize>,
    traversal: cassie_storage::adapter::RowTraversal<'_>,
) -> SourceExecution {
    execute_query_source_in_scope(
        env,
        source,
        cte_context,
        qualify,
        SourceRowScope {
            enclosing: outer_row,
            ..SourceRowScope::default()
        },
        row_budget,
        traversal,
    )
}

#[derive(Clone, Copy, Default)]
pub(super) struct SourceRowScope<'a> {
    pub(super) enclosing: Option<&'a BatchRow>,
    pub(super) preceding: Option<&'a BatchRow>,
    /// What the joins of the plan need of their tables.
    pub(super) inputs: Option<&'a source_join::JoinInputs<'a>>,
    /// The keys that rows of this source need to find a match.
    pub(super) keys: Option<&'a source_join::MatchingKeys<'a>>,
    /// What the plan needs of a source that is a single relation.
    narrowing: Option<source_narrowing::Narrowing<'a>>,
}

impl<'a> SourceRowScope<'a> {
    pub(super) fn visible_to_lateral(self) -> Option<&'a BatchRow> {
        self.preceding.or(self.enclosing)
    }
}

pub(super) fn execute_query_source_in_scope(
    env: &SourceExecutionEnv<'_>,
    source: &QuerySource,
    cte_context: &mut CteContext,
    qualify: bool,
    scope: SourceRowScope<'_>,
    row_budget: Option<usize>,
    traversal: cassie_storage::adapter::RowTraversal<'_>,
) -> SourceExecution {
    let (mut batches, text_fields) = match source {
        QuerySource::Values { rows } if rows.iter().flatten().any(Expr::contains_subquery) => {
            let rows = super::subquery_values::resolve(env, cte_context, rows, scope.enclosing)?;
            source_values::execute(env, &rows, cte_context, scope.enclosing, row_budget)
        }
        QuerySource::Values { rows } => {
            source_values::execute(env, rows, cte_context, scope.enclosing, row_budget)
        }
        QuerySource::Aliased { source, alias, .. } => {
            let (batches, text_fields) = execute_query_source_in_scope(
                env,
                source,
                cte_context,
                false,
                scope,
                row_budget,
                traversal,
            )?;
            let batches = qualify_alias_source(env, batches, alias)?;
            Ok((batches, text_fields))
        }
        QuerySource::Collection(name) => {
            execute_collection_source(env, name, qualify, row_budget, traversal, scope.narrowing)
        }
        QuerySource::TableSample {
            source,
            method,
            rate,
            repeatable,
        } => source_table_sample::execute(
            env,
            source,
            *method,
            (rate, repeatable.as_ref()),
            cte_context,
            scope.enclosing,
            qualify,
        ),
        QuerySource::SingleRow => execute_single_row_source(env),
        QuerySource::TableFunction { name, .. }
            if crate::sql::table_sources::is_graph_table(name) =>
        {
            source_graph_table::execute(env, source, scope.visible_to_lateral(), qualify)
        }
        QuerySource::TableFunction { .. } => source_table_function::execute(
            env,
            source,
            scope.visible_to_lateral(),
            qualify,
            row_budget,
            cte_context,
        ),
        QuerySource::Cte(name) => execute_cte_source(env, cte_context, name, qualify),
        QuerySource::Subquery {
            alias,
            select,
            lateral,
        } => {
            let outer = if *lateral {
                scope.visible_to_lateral()
            } else {
                scope.enclosing
            };
            let needs = (scope.narrowing, row_budget);
            execute_subquery_source(env, cte_context, alias, select, outer, needs)
        }
        QuerySource::Join {
            left,
            right,
            kind,
            on,
            ..
        } => source_join::execute_join_source(
            env,
            source_join::JoinExecutionSpec {
                source,
                left,
                right,
                kind: *kind,
                on,
                scope,
                row_budget,
                traversal: traversal.unnamed(),
            },
            cte_context,
        ),
    }?;
    if !matches!(source, QuerySource::Join { .. }) {
        source_shape::attach_types(env, source, cte_context, &mut batches)?;
    }
    Ok((batches, text_fields))
}

fn qualify_alias_source(
    env: &SourceExecutionEnv<'_>,
    batches: Vec<Batch>,
    alias: &str,
) -> Result<Vec<Batch>, QueryError> {
    let owned = batches.iter().flatten().any(BatchRow::has_lease);
    if owned {
        let (qualifier, _scratch) = source_qualification::alias_qualifier(env, alias)?;
        source_qualification::qualify_owned(env, batches, &qualifier)
    } else {
        Ok(source_rows::qualify_batches(
            batches,
            &cassie_binder::aliases::qualifier(alias),
        ))
    }
}

fn execute_collection_source(
    env: &SourceExecutionEnv<'_>,
    name: &str,
    qualify: bool,
    row_budget: Option<usize>,
    traversal: cassie_storage::adapter::RowTraversal<'_>,
    narrowing: Option<source_narrowing::Narrowing<'_>>,
) -> SourceExecution {
    if name
        .trim()
        .eq_ignore_ascii_case("pg_catalog.pg_projection_checkpoints")
    {
        let batches = source_checkpoint::materialize(env)?;
        return finalize_source_batches(env, batches, Vec::new(), qualify, name);
    }
    if let Some(rows) = source_narrowing::virtual_rows(env, name, narrowing) {
        return finalize_source_batches(
            env,
            materialize_virtual_rows(rows.map_err(QueryError::from)?),
            Vec::new(),
            qualify,
            name,
        );
    }

    if let Some(view) = env.cassie.catalog.get_view(name) {
        let needs = (narrowing, row_budget);
        return source_view::execute_view_source(env, name, &view, qualify, needs);
    }

    if let Some(projection) = env.cassie.catalog.get_materialized_projection(name) {
        return materialized_source::execute(env, name, &projection, qualify, row_budget);
    }

    let batches =
        source_collection::scan_collection(env, name, row_budget, qualify, name, traversal)?;
    Ok((batches, env.cassie.catalog.text_fields(name)))
}

fn execute_single_row_source(env: &SourceExecutionEnv<'_>) -> SourceExecution {
    let mut batches = batch::chunk_rows(vec![BatchRow::new(Vec::new())], batch::DEFAULT_BATCH_SIZE);
    settle_batches(env.controls, &mut batches)?;
    Ok((batches, Vec::new()))
}

fn execute_cte_source(
    env: &SourceExecutionEnv<'_>,
    cte_context: &CteContext,
    name: &str,
    qualify: bool,
) -> SourceExecution {
    let _key_memory = env
        .controls
        .reserve_query_memory(cassie_runtime::memory::retained::add(
            cassie_runtime::memory::retained::mul(name.len(), 2)?,
            2,
        )?)?;
    let qualifier = crate::sql::cte_identity::qualifier(name);
    let relation = cte_context
        .get(name)
        .ok_or_else(|| QueryError::General(format!("relation '{name}' does not exist")))?;
    let rows = super::cte::copy_source_rows(relation, env.controls)?;
    let text_fields = deduce_text_fields(&rows);
    finalize_source_batches(
        env,
        batch::chunk_rows(rows, batch::DEFAULT_BATCH_SIZE),
        text_fields,
        qualify,
        &qualifier,
    )
}

fn execute_subquery_source(
    env: &SourceExecutionEnv<'_>,
    cte_context: &CteContext,
    alias: &str,
    select: &crate::sql::ast::SelectStatement,
    outer_row: Option<&BatchRow>,
    needs: (Option<source_narrowing::Narrowing<'_>>, Option<usize>),
) -> SourceExecution {
    let logical = LogicalPlan {
        command: None,
        source: select.source.clone(),
        collection: alias.to_string(),
        ctes: select.ctes.clone(),
        distinct: select.distinct,
        distinct_on: select.distinct_on.clone(),
        projection: select.projection.clone(),
        filter: select.filter.clone(),
        group_by: select.group_by.clone(),
        grouping_subtotal: select.grouping_subtotal,
        having: select.having.clone(),
        order: select.order.clone(),
        limit: select.limit.clone(),
        offset: select.offset.clone(),
        set: select.set.clone(),
    };
    // Built here rather than by the planner, so it needs the reserved-id
    // rewrite the dispatch entry points apply (see
    // `planner::logical::rewrite_reserved_id_references`); without it a bare
    // `id` in a derived table resolves to nothing, because rows carry the
    // internal identity only under `_id`.
    let mut logical = logical;
    source_narrowing::narrow_subquery(&mut logical, needs, &env.cassie.catalog);
    crate::planner::logical::rewrite_reserved_id_references(&mut logical, &env.cassie.catalog);
    let controls = env.controls.for_uncapped_input();
    let mut subquery_context = cte_context.copy(&controls)?;
    let plan_env = if let Some(binding_context) = env.binding_context {
        super::plan_execution_env_with_binding_context(
            env.cassie,
            env.session,
            binding_context,
            env.user_functions,
            env.params,
            env.parameter_type_oids,
            &controls,
        )
    } else {
        plan_execution_env_with_parameter_oids(
            env.cassie,
            env.session,
            env.user_functions,
            env.params,
            env.parameter_type_oids,
            &controls,
        )
    };
    let rows = execute_plan_with_outer_row(&plan_env, &logical, &mut subquery_context, outer_row)?;
    let text_fields = deduce_text_fields(&rows);
    finalize_source_batches(
        env,
        batch::chunk_rows(rows, batch::DEFAULT_BATCH_SIZE),
        text_fields,
        true,
        alias,
    )
}

fn finalize_source_batches(
    env: &SourceExecutionEnv<'_>,
    mut batches: Vec<Batch>,
    text_fields: Vec<String>,
    qualify: bool,
    qualifier: &str,
) -> SourceExecution {
    if qualify {
        batches = source_qualification::qualify_owned(env, batches, qualifier)?;
    }
    settle_batches(env.controls, &mut batches)?;
    Ok((batches, text_fields))
}

#[path = "source_rows.rs"]
mod source_rows;
pub(crate) use source_rows::{aggregate_signature, expr_key, group_expr_name};
use source_rows::{
    apply_set_operation, attach_outer_scope, distinct_batches, distinct_on_batches,
    distinct_on_resolving, materialize_virtual_rows, plan_uses_aggregate, qualify_batches,
    schema_text_fields, source_row_budget,
};
pub(super) use source_rows::{
    combine_rows, qualify_row, row_lookup_columns, slice_rows, source_contains_lateral,
    source_traversal, RowQualifier,
};
pub(super) use source_rows::{legacy_rollup_aggregate_alias, legacy_rollup_expression_key};

fn try_typed_aggregate(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    owner: Option<&Arc<PhysicalPlan>>,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    if let Some(rows) = aggregate_exec::typed::try_execute_star(env, plan, owner)? {
        return Ok(Some(rows));
    }
    aggregate_exec::typed::try_execute_table(env, plan)
}

/// Answers an aggregate plan from column batches or typed reads.
fn try_aggregate_shortcuts(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    cte_context: &mut CteContext,
    outer_row: Option<&BatchRow>,
    owner: Option<&Arc<PhysicalPlan>>,
) -> Result<Option<super::owned_rows::OwnedRows>, QueryError> {
    if let Some(rows) = aggregate_accel::try_execute_column_batch_aggregate(
        env.cassie,
        env.session,
        plan,
        env.controls,
        env.params,
        env.user_functions,
    )? {
        return Ok(Some(super::owned_rows::OwnedRows::untracked(rows)));
    }
    if outer_row.is_some() {
        return Ok(None);
    }
    if let Some(rows) = try_typed_aggregate(env, plan, owner)? {
        return Ok(Some(super::owned_rows::OwnedRows::untracked(rows)));
    }
    star_groups::try_execute(env, plan, cte_context)
}

pub(super) fn execute_source_query_with_outer_row(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    cte_context: &mut CteContext,
    outer_row: Option<&BatchRow>,
    owner: Option<&Arc<PhysicalPlan>>,
) -> Result<super::owned_rows::OwnedRows, QueryError> {
    check_timeout(env.controls)?;
    let columns = SourceColumns::of(plan, env.params);
    let env = &SourceExecutionEnv {
        columns: columns.as_ref(),
        ..*env
    };
    if outer_row.is_none() {
        if let Some(rows) = super::index_read::materialized_view::execute(env, plan)? {
            return Ok(super::owned_rows::OwnedRows::untracked(rows));
        }
    }
    if let Some(rows) = source_shortcuts::try_execute(env, plan, cte_context, outer_row)? {
        return Ok(super::owned_rows::OwnedRows::untracked(rows));
    }
    let started_at = Instant::now();
    let fulltext_fields = plan_inspection::SearchFields::for_plan(plan, env.params);
    let _enclosing_search =
        source_search_context::enclosing_search(env, plan, cte_context, &fulltext_fields)?;
    if let Some(rows) = source_pull::try_execute(env, plan, cte_context, outer_row)? {
        return Ok(super::owned_rows::OwnedRows::untracked(rows));
    }
    if let Some(rows) = try_aggregate_shortcuts(env, plan, cte_context, outer_row, owner)? {
        return Ok(rows);
    }
    let loaded = source_vector_exact::load(env, plan, cte_context, outer_row)?;
    let (mut batches, text_fields) = (loaded.batches, loaded.text_fields);
    let candidate_rows = loaded
        .scanned_rows
        .unwrap_or_else(|| batches.iter().map(std::vec::Vec::len).sum::<usize>());
    let (search_context, _vocabulary_memory) = source_search_context::build(
        env,
        plan,
        cte_context,
        &batches,
        &text_fields,
        &fulltext_fields,
    )?;
    let phase_env = env.phase_env(search_context.as_ref());
    let resolved_filter;
    let rows = (batches, loaded.filter_applied);
    (batches, resolved_filter) =
        resolve_filter_or_correlate(env, plan, cte_context, rows, search_context.as_ref())?;
    batches = apply_filter_phase(
        batches,
        resolved_filter.as_ref(),
        env.params,
        search_context.as_ref(),
        env.user_functions,
        env.session,
        env.controls,
    )?;
    // Snapshot subtotal inputs before the legacy grouped-subquery pass can
    // merge structurally equal subqueries from independent aggregate calls.
    let subtotal = phases::prepare_subtotal(env, &phase_env, cte_context, plan, &mut batches)?;
    let plan = subtotal.as_ref().map_or(plan, |prepared| &prepared.plan);
    let grouped_subqueries = if plan_uses_aggregate(plan) {
        let search = search_context.as_ref();
        super::subquery_columns::materialize(env, cte_context, plan, &mut batches, search)?
    } else {
        None
    };
    let plan = grouped_subqueries.as_ref().unwrap_or(plan);
    batches = phases::aggregate(&phase_env, batches, plan, cte_context, outer_row)?;
    batches = phases::window(env, cte_context, batches, plan, search_context.as_ref())?;
    let ordered = source_projection::ordered_volatile_outputs(
        env,
        cte_context,
        &mut batches,
        plan,
        search_context.as_ref(),
    )?;
    let plan = ordered.as_ref().map_or(plan, |(plan, _)| plan);
    batches = phases::sort(env, cte_context, batches, plan, search_context.as_ref())?;
    let batches = if super::exists_projection::contains_routine_subquery(
        &plan.projection,
        env.user_functions,
    ) {
        projection::OwnedExpanded::untracked(exists_projection_phase::apply(
            env,
            batches,
            plan,
            cte_context,
            search_context.as_ref(),
        )?)
    } else {
        source_projection::apply_with_terminal_key(batches, plan, &phase_env, loaded.terminal_key)?
    };

    let rows = finalize_plan_rows(&phase_env, plan, cte_context, batches, outer_row)?;
    record_plan_metrics(
        env.cassie,
        env.controls,
        plan,
        &fulltext_fields.scored,
        started_at.elapsed(),
        candidate_rows,
        rows.len(),
    );

    Ok(rows)
}

#[cfg(test)]
pub(super) fn source_execution_env<'a>(
    cassie: &'a Cassie,
    session: Option<&'a CassieSession>,
    user_functions: &'a HashMap<String, FunctionMeta>,
    params: &'a [Value],
    controls: &'a QueryExecutionControls,
) -> SourceExecutionEnv<'a> {
    source_execution_env_with_parameter_oids(cassie, session, user_functions, params, &[], controls)
}

pub(super) fn source_execution_env_with_parameter_oids<'a>(
    cassie: &'a Cassie,
    session: Option<&'a CassieSession>,
    user_functions: &'a HashMap<String, FunctionMeta>,
    params: &'a [Value],
    parameter_type_oids: &'a [i32],
    controls: &'a QueryExecutionControls,
) -> SourceExecutionEnv<'a> {
    SourceExecutionEnv {
        cassie,
        session,
        binding_context: None,
        user_functions,
        params,
        parameter_type_oids,
        controls,
        columns: None,
    }
}

fn load_source_batches(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    cte_context: &mut CteContext,
    outer_row: Option<&BatchRow>,
) -> SourceExecution {
    // A lateral body keeps its own qualifiers (the binder only strips them
    // when no outer row is combined in), so its rows need qualified aliases.
    // Every plan reaches its source here, so a WHERE conjunct that guards a lateral
    // set-returning source applies before the expansion for INSERT ... SELECT, CREATE TABLE AS
    // and correlated subqueries exactly as it does for a top-level SELECT.
    let pushed = crate::planner::lateral_filter::pushed_source(plan, &|name| {
        outer_row.is_some_and(|row| row.get(name).is_some())
    });
    // Scores depend on every row of the table, and an enclosing row can supply
    // names that the filter would otherwise read from this one.
    let needs_corpus = plan_inspection::SearchFields::for_plan(plan, env.params).needs_corpus();
    let reads_every_row = outer_row.is_some() || pushed.is_some() || needs_corpus;
    let rows = if reads_every_row {
        RowSelection::every(source_traversal(plan))
    } else {
        rows_to_read(
            env.cassie,
            env.session,
            plan,
            env.params,
            (Reader::Rows, source_traversal(plan)),
            env.controls,
        )?
    };
    let inputs = if reads_every_row {
        None
    } else {
        source_join::JoinInputs::of(env, plan)
    };
    let (mut batches, text_fields) = execute_query_source_in_scope(
        env,
        pushed.as_ref().unwrap_or(&plan.source),
        cte_context,
        outer_row.is_some(),
        SourceRowScope {
            enclosing: outer_row,
            inputs: inputs.as_ref(),
            narrowing: (!needs_corpus)
                .then(|| source_narrowing::Narrowing::of(plan))
                .flatten(),
            ..SourceRowScope::default()
        },
        source_row_budget(plan, env.controls.max_result_rows),
        rows.traversal(),
    )?;
    if let Some(outer_row) = outer_row {
        batches = attach_outer_scope(batches, outer_row, env.controls)?;
    }
    Ok((batches, text_fields))
}

struct PhaseExecutionEnv<'a> {
    cassie: &'a Cassie,
    session: Option<&'a CassieSession>,
    binding_context: Option<&'a cassie_binder::BindingContext>,
    params: &'a [Value],
    parameter_type_oids: &'a [i32],
    user_functions: &'a HashMap<String, FunctionMeta>,
    controls: &'a QueryExecutionControls,
    search_context: Option<&'a filter::SearchContext>,
}

/// Resolves the plan's `WHERE` EXISTS predicates once, or, when a subquery
/// references the enclosing row, filters `batches` row by row instead and
/// returns no remaining filter.
fn resolve_filter_or_correlate(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    cte_context: &mut CteContext,
    (batches, filter_applied): (Vec<Batch>, bool),
    search_context: Option<&filter::SearchContext>,
) -> Result<(Vec<Batch>, Option<Expr>), QueryError> {
    // A join chain applied every `WHERE` term to its relations already.
    if filter_applied {
        return Ok((batches, None));
    }
    match resolve_plan_filter(&env.plan_env(), plan, cte_context) {
        Ok(filter)
            if !filter.as_ref().is_some_and(|expr| {
                filter::expression_contains_unresolved_routine_subquery(expr, env.user_functions)
            }) =>
        {
            return Ok((batches, filter));
        }
        Ok(_) => {}
        Err(error) => {
            if !plan.filter.as_ref().is_some_and(|expr| {
                super::exists_correlated::contains_exists_or_routine_subquery(
                    expr,
                    env.user_functions,
                )
            }) {
                return Err(error);
            }
        }
    }
    let filter_expr = plan
        .filter
        .as_ref()
        .filter(|expr| {
            super::exists_correlated::contains_exists_or_routine_subquery(expr, env.user_functions)
        })
        .expect("unresolved correlated filter requires a correlated expression");
    let batches = super::exists_correlated::filter_rows_per_outer_row(
        &ExistsResolutionContext {
            cassie: env.cassie,
            session: env.session,
            binding_context: env.binding_context,
            cte_context,
            user_functions: env.user_functions,
            params: env.params,
            parameter_type_oids: env.parameter_type_oids,
            controls: env.controls,
            outer_row: None,
            subqueries: None,
        },
        &plan.source,
        filter_expr,
        batches,
        search_context,
    )?;
    Ok((batches, None))
}

fn resolve_plan_filter(
    env: &PlanExecutionEnv<'_>,
    plan: &LogicalPlan,
    cte_context: &mut CteContext,
) -> Result<Option<Expr>, QueryError> {
    plan.filter.as_ref().map_or(Ok(None), |filter_expr| {
        resolve_exists_expr(
            &ExistsResolutionContext {
                cassie: env.cassie,
                session: env.session,
                binding_context: env.binding_context,
                cte_context,
                user_functions: env.user_functions,
                params: env.params,
                parameter_type_oids: env.parameter_type_oids,
                controls: env.controls,
                outer_row: None,
                subqueries: None,
            },
            filter_expr,
        )
        .map(Some)
    })
}

fn apply_filter_phase(
    batches: Vec<Batch>,
    filter_expr: Option<&Expr>,
    params: &[Value],
    search_context: Option<&filter::SearchContext>,
    user_functions: &HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
    controls: &QueryExecutionControls,
) -> Result<Vec<Batch>, QueryError> {
    let Some(filter_expr) = filter_expr else {
        return Ok(batches);
    };
    let mut batches = filter::filter_batches(
        batches,
        filter_expr,
        params,
        search_context,
        user_functions,
        session,
        controls,
    )?;
    settle_batches(controls, &mut batches)?;
    Ok(batches)
}

fn finalize_plan_rows(
    env: &PhaseExecutionEnv<'_>,
    plan: &LogicalPlan,
    cte_context: &mut CteContext,
    batches: projection::OwnedExpanded,
    outer_row: Option<&BatchRow>,
) -> Result<super::owned_rows::OwnedRows, QueryError> {
    let rows = batches.flatten(env.controls)?;
    if rows.is_tracked() && plan.set.is_none() && plan.limit.is_none() && plan.offset.is_none() {
        return Ok(rows);
    }
    let mut rows = rows.into_legacy();
    if let Some(set) = &plan.set {
        let left_output_names = source_set_names::left_output_names(env, plan, cte_context, &rows)?;
        let mut right_plan = plan_inspection::logical_plan_from_select(&set.right);
        // The left branch was rewritten with the rest of `plan`; the right
        // branch is constructed here and needs the same treatment.
        crate::planner::logical::rewrite_reserved_id_references(
            &mut right_plan,
            &env.cassie.catalog,
        );
        // The right branch is an input relation, not a result: the result-row
        // cap must not truncate it before EXCEPT/INTERSECT consult it.
        let right_controls = env.controls.for_uncapped_input();
        let right_env = if let Some(binding_context) = env.binding_context {
            super::plan_execution_env_with_binding_context(
                env.cassie,
                env.session,
                binding_context,
                env.user_functions,
                env.params,
                env.parameter_type_oids,
                &right_controls,
            )
        } else {
            plan_execution_env_with_parameter_oids(
                env.cassie,
                env.session,
                env.user_functions,
                env.params,
                env.parameter_type_oids,
                &right_controls,
            )
        };
        // A lateral derived table's set-operation branches see the same outer row as the left.
        let right_rows =
            super::dispatch::execute_child_plan(&right_env, &right_plan, cte_context, outer_row)?;
        rows = apply_set_operation(rows, right_rows, &left_output_names, set, env.controls)?;
    }
    if plan.set.is_some() && !plan.order.is_empty() {
        let eval = sort::EvalInput {
            order: &plan.order,
            projection: &[],
            params: env.params,
            search_context: env.search_context,
            user_functions: env.user_functions,
            session: env.session,
        };
        rows = sort::sort_set_rows_with_controls(rows, &eval, env.controls)?;
    }
    Ok(super::owned_rows::OwnedRows::untracked(slice_rows(
        rows,
        plan.offset_value(),
        plan.limit_value(),
    )))
}

fn record_plan_metrics(
    cassie: &Cassie,
    controls: &QueryExecutionControls,
    plan: &LogicalPlan,
    fulltext_fields: &HashSet<String>,
    elapsed: std::time::Duration,
    candidate_rows: usize,
    row_count: usize,
) {
    if !fulltext_fields.is_empty() {
        cassie
            .runtime
            .record_search_execution(controls, elapsed, candidate_rows, row_count);
    }
    if plan_inspection::plan_uses_function(plan, "hybrid_score") {
        cassie
            .runtime
            .record_hybrid_execution(controls, elapsed, candidate_rows, row_count);
    }
    if plan_inspection::plan_uses_vector_operator(plan) {
        cassie
            .runtime
            .record_vector_execution(controls, elapsed, candidate_rows, row_count);
    }
}

#[cfg(test)]
#[path = "source_qualification_tests.rs"]
mod qualification_tests;

#[path = "source_qualification.rs"]
mod source_qualification;

#[cfg(test)]
use super::execute_plan;
#[cfg(test)]
#[path = "source_alias_accounting_tests.rs"]
mod alias_accounting_tests;

#[cfg(test)]
#[path = "source_projection_admission_tests.rs"]
mod projection_admission_tests;

#[cfg(test)]
#[path = "source_projection_scope_tests.rs"]
mod projection_scope_tests;

#[cfg(test)]
#[path = "jsonb_projection_tests.rs"]
mod jsonb_projection_tests;
