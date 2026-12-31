//! Row selection for single-table UPDATE and DELETE.
//!
//! A `WHERE` clause with a `_id = value` condition, or with conditions that
//! scalar indexes cover, names a bounded candidate set. The rows this
//! transaction has staged are part of it. The caller still applies the full
//! original filter to each fetched row.

use crate::app::StatementReadControls;
use std::collections::BTreeSet;

use super::super::index_read::candidates::candidates_for;
use super::super::index_read::named_rows::Reader;
use super::super::scalar_equality_probe::expression_literal;
use super::{
    batch, check_timeout, scan, settle_batches, BatchRow, Cassie, CassieSession, CollectionSchema,
    Expr, QueryError, Value,
};
use crate::catalog::collections::CollectionStorageMode;
use crate::types::row_identity::is_row_identity_column;
use cassie_mutations::write::equality::column_equality;
use cassie_runtime::accounted::AccountedVec;
use cassie_runtime::controls::QueryExecutionControls;

/// The statement whose target rows are selected.
pub(super) struct DmlRowRequest<'a> {
    pub(super) cassie: &'a Cassie,
    pub(super) session: Option<&'a CassieSession>,
    pub(super) table: &'a str,
    pub(super) filter: Option<&'a Expr>,
    pub(super) params: &'a [Value],
}

/// Rows that may satisfy the statement filter: fetched by key when the filter
/// provably names a bounded candidate set, otherwise every row of the table.
pub(super) fn candidate_rows(
    request: &DmlRowRequest<'_>,
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, QueryError> {
    if let Some(rows) = keyed_rows(request, controls)? {
        request.cassie.runtime.record_dml_keyed_row_lookup();
        return Ok(rows);
    }
    request.cassie.runtime.record_dml_full_scan();
    let mut batches = scan::scan(request.cassie, request.session, request.table, controls)?;
    settle_batches(controls, &mut batches)?;
    Ok(batch::flatten_batches(batches))
}

/// Pin committed data and the target collection overlay only while fetching
/// plain DELETE rows. Expression evaluation runs after these scopes drop.
pub(super) fn target_only_rows(
    request: &DmlRowRequest<'_>,
    ids: Option<&BTreeSet<String>>,
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, QueryError> {
    if ids.is_some_and(BTreeSet::is_empty) {
        return Ok(Vec::new());
    }
    let session = request
        .session
        .expect("target-only DELETE has an admitted session");
    let database = session
        .database
        .as_deref()
        .unwrap_or(&request.cassie.default_database);
    let read = session.capture_statement_read_for_target(
        &request.cassie.midge,
        database,
        request.table,
        controls,
    )?;
    let controls = controls.with_statement_read(Some(read));
    let (_read, _overlay) = super::super::entrypoints::enter_statement_read(&controls);
    if let Some(ids) = ids {
        fetch_admitted_rows(request, &target_schema(request)?, ids, &controls)
    } else {
        candidate_rows(request, &controls)
    }
}

/// Read only admitted identities under the write gates: from the current committed
/// view, or from the retained view of a REPEATABLE READ transaction, whose claims
/// already excluded a row that changed while the statement waited.
pub(super) fn current_target_rows(
    request: &DmlRowRequest<'_>,
    ids: &BTreeSet<String>,
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, QueryError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let schema = target_schema(request)?;
    let controls = if request
        .session
        .is_some_and(CassieSession::is_repeatable_read_write)
    {
        super::super::entrypoints::statement_read_controls(
            request.cassie,
            request.session,
            controls,
        )?
    } else {
        current_read_controls(request, controls)?
    };
    let (_read, _overlay) = super::super::entrypoints::enter_statement_read(&controls);
    fetch_admitted_rows(request, &schema, ids, &controls)
}

/// Pin the current committed view. Keep the command-start staged overlay for a
/// modifying WITH statement.
fn current_read_controls(
    request: &DmlRowRequest<'_>,
    controls: &QueryExecutionControls,
) -> Result<QueryExecutionControls, QueryError> {
    let cassie = request.cassie;
    let database = request
        .session
        .and_then(|session| session.database.as_deref())
        .unwrap_or(&cassie.default_database);
    let overlay = controls
        .statement_read()
        .filter(|owner| owner.matches(&cassie.midge, database))
        .and_then(|owner| owner.overlay())
        .filter(|overlay| {
            request
                .session
                .is_some_and(|session| overlay.matches_session(session))
        })
        .cloned();
    let read = if overlay.is_some() {
        crate::app::StatementDataRead::capture_with_overlay(
            &cassie.midge,
            database,
            controls,
            overlay,
        )?
    } else if let Some(session) = request.session {
        session.capture_statement_read(&cassie.midge, database, controls)?
    } else {
        crate::app::StatementDataRead::capture(&cassie.midge, database, controls)?
    };
    Ok(controls.with_statement_read(Some(read)))
}

fn target_schema(request: &DmlRowRequest<'_>) -> Result<CollectionSchema, QueryError> {
    request
        .cassie
        .catalog
        .get_schema(request.table)
        .ok_or_else(|| QueryError::General(format!("collection '{}' not found", request.table)))
}

fn fetch_admitted_rows(
    request: &DmlRowRequest<'_>,
    schema: &CollectionSchema,
    ids: &BTreeSet<String>,
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, QueryError> {
    Ok(fetch_rows(
        request,
        schema,
        ids.iter().map(String::as_str),
        controls,
        true,
    )?
    .expect("an admitted row may have disappeared"))
}

fn keyed_rows(
    request: &DmlRowRequest<'_>,
    controls: &QueryExecutionControls,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let cassie = request.cassie;
    let (Some(filter), Some(schema)) = (request.filter, cassie.catalog.get_schema(request.table))
    else {
        return Ok(None);
    };
    let storage_mode = cassie.catalog.collection_storage_mode(request.table);
    if storage_mode.is_some_and(CollectionStorageMode::uses_column_store_storage)
        || !cassie.index_scans_see_staged_rows(request.session, request.table, controls)
    {
        return Ok(None);
    }
    let mut filter = filter.clone();
    crate::planner::logical::rewrite_expr_for_schema(&mut filter, schema.declares_id());
    if let Some(id) = cassie_planner::physical::conditions(&filter)
        .into_iter()
        .find_map(|condition| identity_key(condition.expr, request.params))
    {
        return fetch_rows(
            request,
            &schema,
            std::iter::once(id.as_str()),
            controls,
            true,
        );
    }
    let Some(candidates) = candidates_for(
        cassie,
        request.session,
        request.table,
        (&filter, request.params),
        Reader::Rows.fetch_cost(),
        controls,
    )?
    else {
        return Ok(None);
    };
    let mut ids = AccountedVec::try_new(controls)?;
    for id in &candidates.ids {
        ids.try_push_with(0, || id.as_str())?;
    }
    let (mut ids, _id_memory) = ids.into_parts();
    // Scans yield rows in key order; keep that order for RETURNING and triggers.
    ids.sort_unstable();
    fetch_rows(request, &schema, ids.iter().copied(), controls, false)
}

/// Fetches `ids` as the same rows the scan produces. A stale index entry whose
/// row is gone makes the result unprovable, so the caller scans instead.
fn fetch_rows<'a>(
    request: &DmlRowRequest<'a>,
    schema: &CollectionSchema,
    ids: impl ExactSizeIterator<Item = &'a str>,
    controls: &QueryExecutionControls,
    missing_is_absent: bool,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let mut rows = Vec::with_capacity(ids.len());
    let template = scan::RowTemplate::whole(Some(schema));
    let count = ids.len();
    let mut stored = request
        .cassie
        .rows_by_id_for_session(request.session, request.table, ids);
    for _ in 0..count {
        check_timeout(controls)?;
        let document = stored.next(controls).map_err(QueryError::from)?;
        let Some(document) = document else {
            if missing_is_absent {
                continue;
            }
            return Ok(None);
        };
        let row = template.document_row(&document);
        rows.push(scan::hydrate_character_arrays(row, controls)?);
    }
    let mut fetched = vec![rows];
    settle_batches(controls, &mut fetched)?;
    Ok(fetched.pop())
}

fn identity_key(expr: &Expr, params: &[Value]) -> Option<String> {
    let (field, value) = column_equality(expr, |literal| expression_literal(literal, params))?;
    if !is_row_identity_column(&crate::catalog::local_name(field)) {
        return None;
    }
    match value {
        serde_json::Value::String(id) => Some(id),
        _ => None,
    }
}
