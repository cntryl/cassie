//! Direct COPY table projections share the captured statement read and its budget.

use super::{portal_identifier_bytes, portal_projection_values, Cassie, CassieSession};
use crate::executor::scan::projected_scan_stream_with_traversal;
use crate::planner::physical::PhysicalPlan;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::{CassieError, QueryResult};
use cassie_storage::adapter::RowTraversal;

pub(crate) type Sink<'a> =
    dyn FnMut(&QueryExecutionControls, QueryResult) -> Result<(), CassieError> + 'a;

/// Decide on the regular executor before publishing any output. A table COPY
/// specifies the declared columns explicitly, even when the client omitted them.
pub(crate) fn stream(
    cassie: &Cassie,
    session: &CassieSession,
    plan: &PhysicalPlan,
    controls: &QueryExecutionControls,
    sink: &mut Sink<'_>,
) -> Result<Option<usize>, CassieError> {
    let Some(spec) = cassie.portal_read_spec(plan) else {
        return Ok(None);
    };
    if spec.includes_wildcard
        || plan.logical.limit.is_some()
        || !plan.logical.ctes.is_empty()
        || cassie.catalog.get_view(&spec.collection).is_some()
        || cassie.catalog.is_materialized_projection(&spec.collection)
        || crate::catalog::virtual_views::schema(&spec.collection).is_some()
    {
        return Ok(None);
    }
    let Some(schema) = cassie.catalog.get_schema(&spec.collection) else {
        return Ok(None);
    };
    let Some(mut source) = projected_scan_stream_with_traversal(
        cassie,
        Some(session),
        &spec.collection,
        &spec.source_fields,
        None,
        RowTraversal::CompleteSource,
        controls,
    )
    .map_err(CassieError::from)?
    else {
        return Ok(None);
    };
    let _identifiers =
        controls.reserve_query_memory(portal_identifier_bytes(&spec, Some(&schema))?)?;
    let columns = cassie.columns_for_plan(&plan.logical, Some(session), &[]);
    let mut count = 0;
    loop {
        controls.check_interruption()?;
        let row = source
            .next_retained_row_with_lookup()
            .map_err(CassieError::from)?;
        if row.is_none() && count != 0 {
            break;
        }
        let mut result = QueryResult::try_builder(controls)?;
        for column in &columns {
            result.try_push_column(column)?;
        }
        result.try_set_command("SELECT")?;
        result.set_returns_rows();
        if let Some(row) = row {
            if count == controls.max_result_rows {
                return Err(CassieError::ResourceLimit(format!(
                    "query result row limit exceeded: more than {count} rows"
                )));
            }
            result.try_push_values(portal_projection_values(
                &spec.projection,
                &row,
                Some(&schema),
            ))?;
            count += 1;
        }
        sink(controls, result.finish()?)?;
        if count == 0 {
            break;
        }
    }
    cassie.runtime.record_read_path_collection_scan(
        &spec.collection,
        spec.source_fields.len(),
        count,
    );
    Ok(Some(count))
}
