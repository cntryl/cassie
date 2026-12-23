//! Borrow the actual phase row while evaluating reached correlated scalar nodes.
use super::source::SourceExecutionEnv;
use super::subquery_runs::Subqueries;
use super::{
    check_timeout, ensure_query_memory_budget, filter, Batch, BatchRow, CteContext,
    ExistsResolutionContext, Expr, LogicalPlan, QueryError, Value,
};

pub(super) fn evaluate(
    env: &SourceExecutionEnv<'_>,
    ctes: &CteContext,
    subqueries: &Subqueries<'_>,
    row: &BatchRow,
    expr: &Expr,
    search: Option<&filter::SearchContext>,
) -> Result<Value, QueryError> {
    check_timeout(env.controls)?;
    let outer = super::exists_projection::outer_row(env, subqueries.source(), row)?;
    let context = ExistsResolutionContext {
        cassie: env.cassie,
        session: env.session,
        binding_context: env.binding_context,
        cte_context: ctes,
        user_functions: env.user_functions,
        params: env.params,
        parameter_type_oids: env.parameter_type_oids,
        controls: env.controls,
        outer_row: Some(&outer),
        subqueries: Some(subqueries),
    };
    let resolve =
        |expr: &Expr,
         local_args: Option<&std::collections::HashMap<String, crate::types::Value>>| {
            super::resolve_exists_expr_with_local_args(&context, expr, local_args)
        };
    filter::evaluate_resolving_exists(
        row,
        expr,
        filter::ExistsValueContext {
            params: env.params,
            search,
            functions: env.user_functions,
            session: env.session,
            resolver: &resolve,
        },
    )
}

pub(super) fn evaluate_with_owner(
    env: &SourceExecutionEnv<'_>,
    ctes: &CteContext,
    subqueries: &Subqueries<'_>,
    row: &BatchRow,
    expr: &Expr,
    search: Option<&filter::SearchContext>,
    memory: &filter::EvaluationMemory,
) -> Result<Value, QueryError> {
    if !super::exists_correlated::contains_exists_or_routine_subquery(expr, env.user_functions) {
        let context = filter::evaluation::ProjectionValueContext {
            params: env.params,
            search,
            functions: env.user_functions,
            session: env.session,
            resolver: None,
        };
        return filter::evaluation::evaluate_projection_value_with_owners(
            row,
            expr,
            &context,
            env.controls,
            Some(memory),
            Some(memory),
        );
    }
    check_timeout(env.controls)?;
    let outer = super::exists_projection::outer_row(env, subqueries.source(), row)?;
    let context = ExistsResolutionContext {
        cassie: env.cassie,
        session: env.session,
        binding_context: env.binding_context,
        cte_context: ctes,
        user_functions: env.user_functions,
        params: env.params,
        parameter_type_oids: env.parameter_type_oids,
        controls: env.controls,
        outer_row: Some(&outer),
        subqueries: Some(subqueries),
    };
    let resolve =
        |expr: &Expr,
         local_args: Option<&std::collections::HashMap<String, crate::types::Value>>| {
            super::resolve_exists_expr_with_local_args(&context, expr, local_args)
        };
    filter::evaluate_source_argument_resolving(
        row,
        expr,
        filter::ExistsValueContext {
            params: env.params,
            search,
            functions: env.user_functions,
            session: env.session,
            resolver: &resolve,
        },
        env.controls,
        memory,
    )
}

pub(super) fn having(
    env: &SourceExecutionEnv<'_>,
    ctes: &CteContext,
    plan: &LogicalPlan,
    mut batches: Vec<Batch>,
    search: Option<&filter::SearchContext>,
) -> Result<Vec<Batch>, QueryError> {
    let Some(having) = plan.having.as_ref() else {
        return Ok(batches);
    };
    let having = super::aggregate_exec::rewrite_aggregate_expr(having, &plan.group_by);
    let _output_memory = ensure_query_memory_budget(env.controls, &batches)?;
    if super::exists_correlated::contains_exists_or_routine_subquery(&having, env.user_functions) {
        let subqueries = Subqueries::of(&plan.source, [&having]);
        for batch in &mut batches {
            let mut failure = None;
            batch.retain(|row| {
                if failure.is_some() {
                    return false;
                }
                match evaluate(env, ctes, &subqueries, row, &having, search) {
                    Ok(Value::Bool(value)) => value,
                    Ok(Value::Null) => false,
                    Ok(_) => {
                        failure = Some(QueryError::General(
                            "Boolean expression requires BOOLEAN or SQL NULL".into(),
                        ));
                        false
                    }
                    Err(error) => {
                        failure = Some(error);
                        false
                    }
                }
            });
            if let Some(error) = failure {
                return Err(error);
            }
        }
    } else {
        batches = filter::filter_batches(
            batches,
            &having,
            env.params,
            search,
            env.user_functions,
            env.session,
        )?;
    }
    ensure_query_memory_budget(env.controls, &batches)?;
    Ok(batches)
}
