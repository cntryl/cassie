use super::{
    controlled_source::PageSize, controlled_storage_error, uses_controlled_row_scan, Cassie,
    CassieSession, ProjectedScanStream, RowDecode, RowTemplate,
};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_storage::adapter::RowTraversal;

#[cfg(test)]
pub(crate) fn projected_scan_stream<'a>(
    cassie: &'a Cassie,
    session: Option<&CassieSession>,
    collection: &str,
    fields: &[String],
    limit: Option<usize>,
    controls: &'a QueryExecutionControls,
) -> Result<Option<ProjectedScanStream<'a>>, crate::executor::QueryError> {
    projected_scan_stream_with_traversal(
        cassie,
        session,
        collection,
        fields,
        limit,
        RowTraversal::CompleteSource,
        controls,
    )
}

pub(crate) fn projected_scan_stream_with_traversal<'a>(
    cassie: &'a Cassie,
    session: Option<&CassieSession>,
    collection: &str,
    fields: &[String],
    limit: Option<usize>,
    traversal: RowTraversal<'_>,
    controls: &'a QueryExecutionControls,
) -> Result<Option<ProjectedScanStream<'a>>, crate::executor::QueryError> {
    if !uses_controlled_row_scan(cassie, collection) {
        return Ok(None);
    }
    let Some(cursor) = cassie
        .open_session_row_cursor_with_traversal(
            session,
            collection,
            RowDecode::ProjectedHistorical(fields.to_vec()),
            traversal,
            controls,
        )
        .map_err(|error| controlled_storage_error(cassie, controls, error))?
    else {
        return Ok(None);
    };
    cassie.runtime.record_parallel_scan_fallback();
    let rows = RowTemplate::projected(fields, cassie.catalog.get_schema(collection).as_ref());
    Ok(Some(ProjectedScanStream {
        cassie,
        cursor,
        _rows_memory: controls.reserve_query_memory(rows.shared_bytes()?)?,
        rows,
        page_size: PageSize::new(1),
        controls,
        remaining: limit.unwrap_or(usize::MAX),
        previous_page_memory: None,
    }))
}

/// Visits one fully decoded and typed row at a time in the authoritative order.
pub(crate) fn visit_complete_full_rows(
    cassie: &Cassie,
    collection: &str,
    controls: &QueryExecutionControls,
    mut visit: impl FnMut(&super::BatchRow) -> Result<(), crate::executor::QueryError>,
) -> Result<(), crate::executor::QueryError> {
    let Some(mut cursor) = cassie
        .open_session_row_cursor_with_traversal(
            None,
            collection,
            RowDecode::Full,
            RowTraversal::CompleteSource,
            controls,
        )
        .map_err(|error| controlled_storage_error(cassie, controls, error))?
    else {
        let (batches, _memory) =
            super::scan_limit_retained(cassie, None, collection, None, controls)?;
        return batches.iter().flatten().try_for_each(visit);
    };

    let schema = cassie.catalog.get_schema(collection);
    let template = RowTemplate::whole(schema.as_ref());
    let _template_memory = controls.reserve_query_memory(template.shared_bytes()?)?;
    let mut rows = 0usize;
    while let Some(document) = cursor
        .next_accounted_document(&cassie.midge, controls)
        .map_err(|error| controlled_storage_error(cassie, controls, error))?
    {
        let (_memory, row) = super::own_document(document.document(), &template, controls)?;
        visit(&row)?;
        rows += 1;
    }
    super::conversion::check_controls(controls)?;
    cassie.runtime.record_parallel_scan_fallback();
    cassie
        .runtime
        .record_statement_storage_access(controls, "data", false, true);
    let fields = schema.map_or(0, |schema| schema.fields.len());
    cassie
        .runtime
        .record_read_path_collection_scan(collection, fields, rows);
    Ok(())
}
