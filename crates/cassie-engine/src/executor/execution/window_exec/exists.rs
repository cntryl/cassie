//! Window arguments resolve against the frame-selected input row.
use super::{typed, Batch, SelectItem, WindowExecutionContext};
use crate::executor::execution::subquery_runs::Subqueries;
use crate::executor::execution::{source::SourceExecutionEnv, CteContext, QueryError, QuerySource};
use crate::executor::filter::SearchContext;

#[cfg(test)]
#[path = "exists_tests.rs"]
mod tests;

pub(in crate::executor::execution) fn apply_resolving(
    env: &SourceExecutionEnv<'_>,
    ctes: &CteContext,
    source: &QuerySource,
    batches: Vec<Batch>,
    projection: &[SelectItem],
    search: Option<&SearchContext>,
) -> Result<Vec<Batch>, QueryError> {
    let subqueries = Subqueries::of_items(source, projection);
    let evaluate = |row: &super::BatchRow, expr: &crate::sql::ast::Expr| {
        super::super::exists_phase::evaluate(env, ctes, &subqueries, row, expr, search)
    };
    let evaluate_owned =
        |row: &super::BatchRow,
         expr: &crate::sql::ast::Expr,
         memory: &crate::executor::filter::EvaluationMemory| {
            super::super::exists_phase::evaluate_with_owner(
                env,
                ctes,
                &subqueries,
                row,
                expr,
                search,
                memory,
            )
        };
    let evaluators = super::PhaseEvaluators {
        ordinary: &evaluate,
        owned: &evaluate_owned,
    };
    typed::apply(
        batches,
        projection,
        None,
        &WindowExecutionContext {
            params: env.params,
            search_context: search,
            user_functions: env.user_functions,
            session: env.session,
            controls: env.controls,
            evaluate: Some(&evaluators),
            output_memory: None,
        },
    )
}
