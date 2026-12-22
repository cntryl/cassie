//! Retain only the ordered SQL window when a covered prefix has a different native order.
use cassie_storage::adapter::{QueryStorageRequest, StagedIndexRows};
use std::mem::size_of;
use std::num::NonZeroUsize;
use std::sync::Arc;

use super::{record_scalar_index_read_path, ScalarIndexPredicateResolution, ScalarIndexReadSpec};
use crate::executor::batch::{Batch, BatchRow};
use crate::executor::execution::projected_read::{
    finish_projected_top_k, projected_scan_limit, ProjectedReadFinalization,
    ProjectedReadIndexUsage,
};
use crate::executor::{scan, sort, QueryError};
use crate::sql::ast::{Expr, QuerySource, SelectItem};
use crate::sql::ColumnIdentifierPath;
use cassie_planner::physical::{ScalarIndexNullKeys, ScalarIndexPlanPath};
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::add;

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
    let longest_reference = spec
        .scan_fields
        .iter()
        .map(String::len)
        .chain(plan.order.iter().filter_map(|order| match &order.expr {
            Expr::Column(name) => Some(name.len()),
            _ => None,
        }))
        .max()
        .unwrap_or_default();
    let identifier_bytes = scan::identifier_scratch_bytes(longest_reference, schema.as_ref())?;
    let mut identifier_scratch = None;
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
    let staged = cassie.staged_index_scan(finalization.session, &spec.collection, &spec.index)?;
    cassie.midge.visit_scalar_index_documents_with_staged(
        &spec.index,
        &spec.request,
        staged.as_ref().map(|staged| staged as &dyn StagedIndexRows),
        &controls.storage_request(),
        |document| -> Result<bool, QueryError> {
            // Sizing, conversion and sorting resolve identifiers. Once a hit
            // arrives, reuse one scratch allowance across all candidates.
            if identifier_scratch.is_none() {
                identifier_scratch = Some(controls.reserve_query_memory(identifier_bytes)?);
            }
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
    drop(identifier_scratch);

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

pub(super) fn direct_order_and_projection(plan: &crate::planner::logical::LogicalPlan) -> bool {
    plan.projection
        .iter()
        .all(|item| matches!(item, SelectItem::Column { name, .. } if unqualified_column(name)))
        && plan.order.iter().all(|ordering| {
            let Expr::Column(name) = &ordering.expr else {
                return false;
            };
            unqualified_column(name) && sort::alias_expr(&ordering.expr, &plan.projection).is_none()
        })
}

fn unqualified_column(name: &str) -> bool {
    ColumnIdentifierPath::parse(name).is_ok_and(|path| !path.is_qualified())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Instant;

    use super::{
        direct_order_and_projection, scan, sort, supported_window, try_execute, Expr,
        ProjectedReadFinalization, ScalarIndexPlanPath,
    };
    use crate::app::Cassie;
    use crate::config::CassieRuntimeConfig;
    use crate::executor::execution::build_logical_plan_in_session;
    use crate::executor::QueryError;
    use cassie_runtime::controls::QueryExecutionControls;
    use cassie_runtime::CassieError;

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

    #[test]
    fn should_admit_prefix_identifier_scratch_before_converting_a_row() {
        // Arrange
        let config = CassieRuntimeConfig::default();
        let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("memory fixture");
        cassie.startup().expect("start fixture");
        let session = cassie.create_session("tester", None);
        let field = format!("Score_{}", "x".repeat(512));
        for sql in [
            format!(r#"CREATE TABLE prefix_scratch (id TEXT, "{field}" BIGINT NOT NULL)"#),
            format!(r#"INSERT INTO prefix_scratch ("{field}") VALUES (1)"#),
            format!(
                r#"CREATE INDEX prefix_scratch_score_idx ON prefix_scratch USING btree ("{field}")"#
            ),
        ] {
            cassie.execute_sql(&session, &sql, vec![]).expect("fixture");
        }
        let sql = format!(
            r#"SELECT _id AS id FROM prefix_scratch ORDER BY "{field}" DESC, _id ASC LIMIT 1"#
        );
        let parsed = crate::sql::parse_statement(&sql).expect("query");
        let plan = build_logical_plan_in_session(&cassie, Some(&session), &parsed)
            .expect("bind the fixture's catalog-scoped collection");
        let spec =
            super::super::scalar_index_read_spec(&cassie, Some(&session), None, &plan, &[], false)
                .expect("plan the scalar read")
                .expect("select the fixture's score index");
        assert_eq!(spec.path, ScalarIndexPlanPath::PrefixScan);
        assert_eq!(spec.collection, spec.index.collection);
        let Expr::Column(order_field) = &plan.order[0].expr else {
            panic!("expected a direct column order");
        };
        let schema = cassie.catalog.get_schema(&spec.collection).expect("schema");
        let scratch = scan::identifier_scratch_bytes(order_field.len(), Some(&schema))
            .expect("identifier scratch size");
        let functions = HashMap::new();

        // Act
        let execute = |budget| {
            let mut limits = config.limits.clone();
            limits.query_memory_budget_bytes = budget;
            let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
            let finalization = ProjectedReadFinalization {
                cassie: &cassie,
                session: Some(&session),
                plan: &plan,
                user_functions: &functions,
                params: &[],
                controls: &controls,
                apply_filter: false,
                apply_sort: true,
                index_usage: None,
            };
            assert!(supported_window(finalization, &spec).is_some());
            let outcome = try_execute(finalization, &spec).map(|rows| rows.map(|rows| rows.len()));
            assert_eq!(controls.current_query_memory_bytes(), 0);
            (outcome, controls.peak_query_memory_bytes())
        };
        let (scratch_denied, decoded_bytes) = execute(scratch - 1);
        let (calibrated, peak) = execute(64 * 1_024);
        let (limited, _) = execute(
            peak.checked_sub(1)
                .expect("the selected read reserves memory"),
        );
        let (at_peak, _) = execute(peak);

        // Assert
        assert!(
            matches!(
                &scratch_denied,
                Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
            ),
            "insufficient scratch must fail: {scratch_denied:?}"
        );
        assert!(decoded_bytes > 0 && peak >= scratch + decoded_bytes);
        assert_eq!(calibrated.expect("measure the selected prefix"), Some(1));
        assert!(
            matches!(
                &limited,
                Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
            ),
            "one byte below the measured peak must fail: {limited:?}"
        );
        assert_eq!(
            at_peak.expect("the measured budget admits the same prefix"),
            Some(1)
        );
    }
}
