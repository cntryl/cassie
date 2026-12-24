//! The column names of a set operation's result, which its first part gives.

use super::super::cte::context_fields;
use super::{aggregate, BatchRow, CteContext, LogicalPlan, PhaseExecutionEnv, QueryError};
use crate::sql::ast::SelectItem;
use crate::types::ColumnName;

/// The names of the columns of the first part, `plan`, which returned
/// `left_rows`. Without a row they are told from its list, where a `*` stands
/// for the columns of its source.
pub(super) fn left_output_names(
    env: &PhaseExecutionEnv<'_>,
    plan: &LogicalPlan,
    cte_context: &CteContext,
    left_rows: &[BatchRow],
) -> Result<Vec<ColumnName>, QueryError> {
    if let Some(row) = left_rows.first() {
        return Ok(row.entries().iter().map(|(name, _)| name.clone()).collect());
    }
    let catalog = &env.cassie.catalog;
    let starred = plan
        .projection
        .iter()
        .any(|item| matches!(item, SelectItem::Wildcard));
    let star = if starred {
        let queries = context_fields(cte_context, env.controls)?;
        crate::sql::binder::star_row_fields(&plan.source, &queries, catalog, env.user_functions)
            .ok()
    } else {
        None
    };
    let collection_schema = catalog.get_schema(&plan.collection);
    Ok(aggregate::columns_from_projection_with_wildcard(
        &plan.projection,
        collection_schema.as_ref(),
        star.as_deref(),
        env.user_functions,
        &[],
    )
    .into_iter()
    .map(|column| column.name.into())
    .collect())
}
