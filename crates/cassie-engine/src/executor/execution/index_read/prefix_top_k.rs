//! Retain only the ordered SQL window when a covered prefix has a different native order.
use std::mem::size_of;
use std::num::NonZeroUsize;
use std::sync::Arc;

use super::{record_scalar_index_read_path, ScalarIndexPredicateResolution, ScalarIndexReadSpec};
use crate::executor::batch::{Batch, BatchRow};
use crate::executor::execution::projected_read::{
    finish_projected_top_k, projected_scan_limit, ProjectedReadFinalization,
    ProjectedReadIndexUsage,
};
use crate::executor::retained_memory::add;
use crate::executor::{scan, sort, QueryError};
use crate::planner::physical::{ScalarIndexNullKeys, ScalarIndexPlanPath};
use crate::runtime::QueryMemoryReservation;
use crate::sql::ast::{Expr, QuerySource, SelectItem};
use crate::sql::ColumnIdentifierPath;

pub(super) fn try_execute(
    finalization: ProjectedReadFinalization<'_>,
    spec: &ScalarIndexReadSpec,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let Some(window) = supported_window(finalization, spec) else {
        return Ok(None);
    };
    let plan = finalization.plan;
    let controls = finalization.controls;
    let cassie = finalization.cassie;
    let schema = cassie.catalog.get_schema(&spec.collection);
    let owner_bytes = size_of::<QueryMemoryReservation>() + 2 * size_of::<usize>();
    let lookup_bytes = scan::projected_lookup_bytes(&spec.scan_fields, schema.as_ref())?;
    let row_overhead = add(lookup_bytes, owner_bytes)?;
    let eval = sort::EvalInput {
        order: &plan.order,
        projection: &plan.projection,
        params: finalization.params,
        search_context: None,
        user_functions: finalization.user_functions,
        session: finalization.session,
    };
    let mut top = sort::StreamingTopK::new(window, eval, controls)?;
    let mut visited = 0_usize;
    // Native order cannot satisfy this SQL order. Visit the whole eligible
    // prefix and apply OFFSET/LIMIT only after the SQL comparison.
    cassie.midge.visit_scalar_index_documents(
        &spec.index,
        &spec.request,
        &controls.storage_request(),
        |document| -> Result<bool, QueryError> {
            let row_bytes =
                scan::projected_row_bytes(&document, &spec.scan_fields, schema.as_ref())?;
            let memory = controls.reserve_query_memory(add(row_bytes, row_overhead)?)?;
            let row =
                scan::projected_document_to_row(&document, &spec.scan_fields, schema.as_ref())
                    .with_query_memory(Some(Arc::new(memory)));
            let row = scan::hydrate_character_arrays(row, controls)?;
            top.push(row)?;
            visited = visited.saturating_add(1);
            Ok(true)
        },
    )?;

    let header = controls.reserve_query_memory(size_of::<Batch>())?;
    let (rows, mut slots) = top.into_rows()?;
    slots.absorb(header);
    let rows = finish_projected_top_k(
        ProjectedReadFinalization {
            apply_sort: false,
            index_usage: Some(ProjectedReadIndexUsage::CoveringScalarIndex),
            ..finalization
        },
        vec![rows],
        slots,
        None,
    )?;
    record_scalar_index_read_path(cassie, spec, visited);
    Ok(Some(rows))
}

fn supported_window(
    finalization: ProjectedReadFinalization<'_>,
    spec: &ScalarIndexReadSpec,
) -> Option<NonZeroUsize> {
    let plan = finalization.plan;
    if !spec.covered
        || spec.sort_applied
        || !matches!(spec.path, ScalarIndexPlanPath::PrefixScan)
        || !matches!(
            spec.predicate_resolution,
            ScalarIndexPredicateResolution::Exact
        )
        || !matches!(spec.null_keys, ScalarIndexNullKeys::Excluded)
        || spec.request.limit.is_some()
        || !spec.timestamp_fields.is_empty()
        || spec.index.predicate.is_some()
        || !spec.index.expressions.is_empty()
        || finalization.controls.uses_relational_cte_boundary()
        || !matches!(plan.source, QuerySource::Collection(_))
        || plan.limit_value().is_none_or(|limit| limit <= 0)
        || !direct_order_and_projection(plan)
    {
        return None;
    }
    projected_scan_limit(plan.limit_value(), plan.offset_value()).and_then(NonZeroUsize::new)
}

fn direct_order_and_projection(plan: &crate::planner::logical::LogicalPlan) -> bool {
    plan.projection.iter().all(|item| {
        matches!(item, SelectItem::Column { name, .. } if unqualified_column(name))
    }) && plan.order.iter().all(|ordering| {
        let Expr::Column(name) = &ordering.expr else {
            return false;
        };
        unqualified_column(name)
            && !plan.projection.iter().any(
                |item| matches!(item, SelectItem::Column { alias: Some(alias), .. } if alias == name),
            )
    })
}

fn unqualified_column(name: &str) -> bool {
    ColumnIdentifierPath::parse(name).is_ok_and(|path| !path.is_qualified())
}

#[cfg(test)]
mod tests {
    use super::{direct_order_and_projection, sort, Expr};

    #[test]
    fn should_decline_direct_order_given_a_shadowing_quoted_projection() {
        // Arrange
        let plans = [
            r#"SELECT _id AS "Score" FROM ranked ORDER BY "Score" DESC, _id ASC LIMIT 2"#,
            r#"SELECT _id AS id FROM ranked ORDER BY "Score" DESC, _id ASC LIMIT 2"#,
        ]
        .map(|sql| {
            let statement = crate::sql::parse_statement(sql).expect("ordered SQL");
            crate::planner::logical::plan(&crate::sql::binder::BoundStatement {
                statement,
                indexes: Vec::new(),
            })
            .expect("ordered logical plan")
        });

        // Act
        let eligibility = plans.each_ref().map(direct_order_and_projection);
        let alias = sort::alias_expr(&plans[0].order[0].expr, &plans[0].projection);

        // Assert
        assert!(matches!(alias, Some(Expr::Column(name)) if name == "_id"));
        assert_eq!(eligibility, [false, true]);
    }
}
