//! Typed aggregate selection and execution over a single table.

use super::{
    check_controls, eligible, explain_shape, finish_row, grouped, input_calls_routine_subquery,
    mul, open_filtered, predicate, prepare_specs, scan, workers, BatchRow, Cassie, FunctionMeta,
    LogicalPlan, PlanShape, QueryError, QuerySource, Spec, State, Value, DEFAULT_BATCH_SIZE,
};
use crate::executor::execution::plan_inspection::SearchFields;
use crate::executor::execution::source::{stored_table_context, SourceExecutionEnv};
use crate::executor::filter::SearchContext;
use cassie_runtime::controls::TypedDecline;
use std::mem::size_of;

/// Folds an aggregate over one stored table from typed batches, or declines.
pub(in crate::executor::execution) fn try_execute(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let functions = env.user_functions;
    if !eligible(plan) || calls_routine_subquery(plan, functions) {
        return Ok(None);
    }
    let work = env.controls.statement_work();
    let grouped = !plan.group_by.is_empty();
    let observation = (work.observes_source_reads()
        && matches!(&plan.source, QuerySource::Collection(_))
        && (grouped
            || crate::sql::functions::projection_or_order_has_aggregate(
                &plan.projection,
                &plan.order,
            )))
    .then_some(work);
    if let Some(work) = observation {
        if grouped {
            work.record_typed_grouped_aggregate_attempt();
        } else {
            work.record_typed_aggregate_attempt();
        }
    }
    let result = execute_selected_table(env, plan);
    if let (Some(work), Ok(rows)) = (observation, &result) {
        if let Some(rows) = rows {
            work.record_typed_output(rows.len());
        }
        match (grouped, rows.is_some()) {
            (true, true) => work.record_typed_grouped_aggregate_completion(),
            (true, false) => work.record_typed_grouped_aggregate_decline(),
            (false, true) => work.record_typed_aggregate_completion(),
            (false, false) => work.record_typed_aggregate_decline(),
        }
    }
    result
}

fn execute_selected_table(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let SourceExecutionEnv {
        cassie,
        session,
        params,
        user_functions: functions,
        controls,
        ..
    } = *env;
    let work = controls.statement_work();
    check_controls(controls)?;
    let floor = mul(DEFAULT_BATCH_SIZE, size_of::<Value>())?;
    if controls
        .query_memory_budget_bytes
        .saturating_sub(controls.current_query_memory_bytes())
        < floor
    {
        work.record_typed_decline_reason(TypedDecline::MemoryFloor);
        return Ok(None);
    }
    let QuerySource::Collection(collection) = &plan.source else {
        work.record_typed_decline_reason(TypedDecline::UnsupportedSource);
        return Ok(None);
    };
    if crate::catalog::virtual_views::schema(collection).is_some()
        || cassie.catalog.get_view(collection).is_some()
        || !scan::uses_controlled_row_scan(cassie, collection)
    {
        work.record_typed_decline_reason(TypedDecline::UnsupportedSource);
        return Ok(None);
    }
    let (schema, _schema_memory) = cassie
        .catalog
        .clone_schema_with_controls(collection, controls)?;
    let Some(schema) = schema else {
        work.record_typed_decline_reason(TypedDecline::UnsupportedSource);
        return Ok(None);
    };
    let search = table_search(env, plan, collection, &schema)?;
    let scope = predicate::Scope {
        params,
        session,
        functions,
        search: search.as_ref(),
    };
    if !plan.group_by.is_empty() {
        return grouped::execute(cassie, plan, &schema, scope, controls);
    }
    let Some((mut prepared, mut program)) = prepare_specs(plan, &schema, controls)? else {
        work.record_typed_decline_reason(TypedDecline::UnsupportedProjection);
        return Ok(None);
    };
    if !predicate::prepare(plan.filter.as_ref(), &schema, params, &mut prepared)? {
        work.record_typed_decline_reason(TypedDecline::UnsupportedPredicate);
        return Ok(None);
    }
    let Some(mut stream) =
        open_filtered(cassie, session, plan, params, &prepared.fields, controls)?
    else {
        work.record_typed_decline_reason(TypedDecline::UnavailableTransport);
        return Ok(None);
    };
    crate::executor::execution::projected_read::prune_stream(
        &mut stream,
        plan.filter.as_ref(),
        &|field| crate::executor::scan::field_data_type(Some(&schema), field).cloned(),
    );
    configure_cached_filter(cassie, plan, &prepared.specs, &mut stream);
    program.prepare_inputs(&prepared.specs, controls);
    let diagnostic = workers::consume_stream(
        cassie,
        stream,
        program.inputs.as_ref().expect("prepared scalar inputs"),
        &mut prepared.specs,
        plan.filter.as_ref(),
        scope,
        controls,
    )?;
    check_controls(controls)?;
    if controls.max_result_rows == 0 {
        return Err(cassie_runtime::CassieError::ResourceLimit(
            "query result row limit exceeded".to_owned(),
        )
        .into());
    }
    let output = vec![finish_projection(env, &program, prepared.specs)?];
    check_controls(controls)?;
    record_workers(cassie, &diagnostic);
    // Operator completion is separate from the enclosing SQL result publication.
    tracing::trace!(target: "cassie::typed_profile", event = "typed_aggregate_complete",
        selected_input_rows = diagnostic.rows, workers = diagnostic.workers,
        aggregate_fields = output.first().map_or(0, |row| row.entries().len()),
        current_admitted_query_bytes = controls.current_query_memory_bytes(),
        peak_admitted_query_bytes = controls.peak_query_memory_bytes(),
    );
    Ok(Some(output))
}

fn finish_projection(
    env: &SourceExecutionEnv<'_>,
    program: &super::program::Program,
    specs: Vec<Spec>,
) -> Result<BatchRow, QueryError> {
    if program.outputs.is_empty() {
        return finish_row(specs, env.controls);
    }
    let states = specs.into_iter().map(|spec| (spec.name.into(), spec.state));
    program.finish(env, states)
}

fn record_workers(cassie: &Cassie, diagnostic: &workers::Diagnostics) {
    if diagnostic.workers > 1 {
        cassie.runtime.record_parallel_aggregation(
            diagnostic.workers,
            diagnostic.partitions,
            diagnostic.rows,
            1,
        );
    } else {
        cassie
            .runtime
            .record_parallel_aggregation_fallback(diagnostic.fallback);
    }
}

/// The settings of the columns of `collection` that the plan searches. Reads no
/// statistics for a plan that this path declines.
fn table_search(
    env: &SourceExecutionEnv<'_>,
    plan: &LogicalPlan,
    collection: &str,
    schema: &cassie_catalog::CollectionSchema,
) -> Result<Option<SearchContext>, QueryError> {
    let searched = SearchFields::for_plan(plan, env.params);
    if searched.references.is_empty()
        || !matches!(
            explain_shape(plan, schema, env.params, env.controls)?,
            PlanShape::Fields(_)
        )
    {
        return Ok(None);
    }
    let references = searched.references.iter().collect::<Vec<_>>();
    stored_table_context(env, collection, &references, searched.needs_statistics()).map(Some)
}

/// A routine that reads a subquery needs the row path's resolver.
fn calls_routine_subquery(
    plan: &LogicalPlan,
    functions: &std::collections::HashMap<String, FunctionMeta>,
) -> bool {
    input_calls_routine_subquery(plan, functions)
        || plan.having.iter().any(|having| {
            crate::executor::filter::expression_contains_routine_subquery(having, functions)
        })
}

fn configure_cached_filter(
    cassie: &Cassie,
    plan: &LogicalPlan,
    specs: &[Spec],
    stream: &mut scan::TypedScanStream<'_>,
) {
    let Some(predicate) = plan.filter.as_ref() else {
        return;
    };
    if cassie.runtime.limits().parallel_aggregation_workers <= 1
        && specs.iter().all(|spec| {
            matches!(spec.state, State::Count(_) | State::Sum { .. })
                && spec.filter.is_none()
                && spec.distinct.is_none()
                && spec.expression.is_none()
        })
    {
        stream.pack_cached_integer_where(predicate, |reference, stored| reference == stored);
    }
}
