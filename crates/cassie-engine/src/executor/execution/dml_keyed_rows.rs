//! Row selection for single-table UPDATE and DELETE.
//!
//! A `WHERE` clause with a `_id = value` conjunct, or with `column = value`
//! conjuncts over scalar-indexed columns, names a bounded candidate set. Only those
//! rows are fetched and charged to the query memory budget; the caller still applies
//! the full original filter to each of them. Every other shape scans the table.

use std::collections::{BTreeSet, HashMap};

use super::super::scalar_equality_probe::{
    expression_literal, probe_scalar_equality, probe_scalar_index_prefixes,
    ControlledScalarCandidates,
};
use super::{
    batch, check_timeout, ensure_query_memory_budget, scan, BatchRow, Cassie, CassieSession,
    CollectionSchema, Expr, QueryError, QueryExecutionControls, Value,
};
use crate::app::TransactionRowChange;
use crate::runtime::accounted::AccountedVec;
use crate::sql::{ast::BinaryOp, ColumnIdentifierPath};
use crate::types::row_identity::is_row_identity_column;
use crate::types::DataType;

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
    let batches = scan::scan(request.cassie, request.session, request.table, controls)?;
    ensure_query_memory_budget(controls, &batches)?;
    Ok(batch::flatten_batches(batches))
}

/// Read only admitted identities from the current committed view under the write
/// gates. Keep the command-start staged overlay for a modifying WITH statement.
pub(super) fn current_target_rows(
    request: &DmlRowRequest<'_>,
    ids: &BTreeSet<String>,
    controls: &QueryExecutionControls,
) -> Result<Vec<BatchRow>, QueryError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let cassie = request.cassie;
    let schema = cassie
        .catalog
        .get_schema(request.table)
        .ok_or_else(|| QueryError::General(format!("collection '{}' not found", request.table)))?;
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
    let controls = controls.with_statement_read(Some(read));
    let (_read, _overlay) = super::super::entrypoints::enter_statement_read(&controls);
    Ok(fetch_rows(
        request,
        &schema,
        ids.iter().map(String::as_str),
        &controls,
        true,
    )?
    .expect("an admitted row may have disappeared"))
}

fn keyed_rows(
    request: &DmlRowRequest<'_>,
    controls: &QueryExecutionControls,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let Some(filter) = request.filter else {
        return Ok(None);
    };
    let cassie = request.cassie;
    let Some(schema) = cassie.catalog.get_schema(request.table) else {
        return Ok(None);
    };
    // Column-store targets still require the typed scan. Row-store point reads
    // can read the statement's staged row directly.
    if cassie
        .catalog
        .collection_storage_mode(request.table)
        .is_some_and(crate::catalog::collections::CollectionStorageMode::uses_column_store_storage)
    {
        return Ok(None);
    }
    let mut rewritten = filter.clone();
    crate::planner::logical::rewrite_expr_for_schema(&mut rewritten, schema.declares_id());
    let mut conjuncts = Vec::new();
    collect_conjuncts(&rewritten, &mut conjuncts);
    if let Some(id) = conjuncts
        .iter()
        .find_map(|conjunct| identity_key(conjunct, request.params))
    {
        return fetch_rows(
            request,
            &schema,
            std::iter::once(id.as_str()),
            controls,
            true,
        );
    }
    let equalities = conjuncts
        .into_iter()
        .filter_map(|expr| {
            indexable_equality(cassie, request, expr).map(|(field, value)| (expr, field, value))
        })
        .collect::<Vec<_>>();
    let probes = match composite_equality_probe(request, &equalities, controls)? {
        Some(probe) => vec![probe],
        None => {
            let mut probes = Vec::new();
            for (_, field, value) in &equalities {
                if let Some(candidates) = probe_scalar_equality(
                    cassie,
                    request.session,
                    request.table,
                    (field, value.clone()),
                    controls,
                )? {
                    probes.push(candidates);
                }
            }
            probes
        }
    };
    let Some(ids) = intersect_ids(&probes) else {
        return Ok(None);
    };
    fetch_index_rows(request, &schema, &ids, &equalities, controls)
}

// Index hits belong to the committed statement view. Replace changed hits and
// consider matching staged rows before fetching payloads.
fn fetch_index_rows(
    request: &DmlRowRequest<'_>,
    schema: &CollectionSchema,
    ids: &[String],
    equalities: &[(&Expr, String, serde_json::Value)],
    controls: &QueryExecutionControls,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let staged = request
        .session
        .map(|session| session.staged_write_snapshot(request.table));
    if let Some(staged) = staged.filter(|snapshot| !snapshot.is_empty()) {
        let changes = staged.ordered_changes();
        let mut visible_ids = AccountedVec::try_new(controls)?;
        for id in ids {
            if !changes.contains_key(id) {
                visible_ids.try_push_with(0, || id.as_str())?;
            }
        }
        let functions = HashMap::new();
        for (id, change) in changes {
            check_timeout(controls)?;
            let TransactionRowChange::Upsert(payload) = change else {
                continue;
            };
            let row = scan::document_to_row(
                &crate::midge::adapter::DocumentRef {
                    id: id.clone(),
                    payload: payload.clone(),
                },
                Some(schema),
            );
            let mut matches = true;
            for (expr, _, _) in equalities {
                if !matches!(
                    super::filter::evaluate_expr_value(
                        &row,
                        expr,
                        request.params,
                        None,
                        &functions,
                        request.session,
                        None,
                    )?,
                    Value::Bool(true)
                ) {
                    matches = false;
                    break;
                }
            }
            if matches {
                visible_ids.try_push_with(0, || id.as_str())?;
            }
        }
        let (mut visible_ids, _memory) = visible_ids.into_parts();
        visible_ids.sort_unstable();
        return fetch_rows(
            request,
            schema,
            visible_ids.iter().copied(),
            controls,
            false,
        );
    }
    fetch_rows(
        request,
        schema,
        ids.iter().map(String::as_str),
        controls,
        false,
    )
}

fn composite_equality_probe(
    request: &DmlRowRequest<'_>,
    equalities: &[(&Expr, String, serde_json::Value)],
    controls: &QueryExecutionControls,
) -> Result<Option<ControlledScalarCandidates>, QueryError> {
    use super::super::index_probe_canonicalization::{
        canonicalize_index_probe_value, probe_comparison_is_exact,
    };

    let cassie = request.cassie;
    let table = request.table;
    if equalities.len() < 2 {
        return Ok(None);
    }
    let candidate = cassie
        .catalog
        .list_query_indexes(table)
        .into_iter()
        .filter(|index| {
            index.kind == crate::catalog::IndexKind::Scalar
                && index.predicate.is_none()
                && index.access_method() == "btree"
                && super::super::index_read::index_trailing_keys_not_null(cassie, table, index)
                && request
                    .session
                    .is_none_or(|session| session.transaction_index_visible(index, &cassie.catalog))
        })
        .filter_map(|index| {
            let prefix = index
                .normalized_fields()
                .iter()
                .map_while(|indexed| {
                    let indexed = ColumnIdentifierPath::stored_field_key(indexed);
                    let (_, field, value) = equalities.iter().find(|(_, field, _)| {
                        indexed == ColumnIdentifierPath::reference_field_key(field)
                    })?;
                    if !probe_comparison_is_exact(cassie, table, field, value)
                        || super::super::index_read::signed_zero_probe_counterpart(
                            cassie, table, field, value,
                        )
                        .is_some()
                    {
                        return None;
                    }
                    let mut value = value.clone();
                    canonicalize_index_probe_value(cassie, table, field, &mut value);
                    Some(value)
                })
                .collect::<Vec<_>>();
            (prefix.len() >= 2).then_some((index, prefix))
        })
        .max_by_key(|(_, prefix)| prefix.len());
    candidate
        .map(|(index, prefix)| probe_scalar_index_prefixes(cassie, &index, [prefix], controls))
        .transpose()
}

fn intersect_ids(probes: &[ControlledScalarCandidates]) -> Option<Vec<String>> {
    let (first, rest) = probes.split_first()?;
    let mut ids = first
        .ids
        .iter()
        .filter(|id| rest.iter().all(|other| other.ids.contains(*id)))
        .cloned()
        .collect::<Vec<_>>();
    // Scans yield rows in key order; keep that order for RETURNING and triggers.
    ids.sort_unstable();
    Some(ids)
}

/// Fetches `ids` as the same rows the scan produces. A stale index entry whose
/// row is gone makes the result unprovable, so the caller scans instead.
fn fetch_rows<'a>(
    request: &DmlRowRequest<'_>,
    schema: &CollectionSchema,
    ids: impl ExactSizeIterator<Item = &'a str>,
    controls: &QueryExecutionControls,
    missing_is_absent: bool,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let mut rows = Vec::with_capacity(ids.len());
    for id in ids {
        check_timeout(controls)?;
        let document = request
            .cassie
            .get_document_for_session(request.session, request.table, id)
            .map_err(QueryError::from)?;
        let Some(document) = document else {
            if missing_is_absent {
                continue;
            }
            return Ok(None);
        };
        let row = scan::document_to_row(&document, Some(schema));
        rows.push(scan::hydrate_character_arrays(row, controls)?);
    }
    let fetched = [rows];
    ensure_query_memory_budget(controls, &fetched)?;
    let [rows] = fetched;
    Ok(Some(rows))
}

fn collect_conjuncts<'a>(expr: &'a Expr, conjuncts: &mut Vec<&'a Expr>) {
    if let Expr::Binary {
        left,
        op: BinaryOp::And,
        right,
    } = expr
    {
        collect_conjuncts(left, conjuncts);
        collect_conjuncts(right, conjuncts);
    } else {
        conjuncts.push(expr);
    }
}

/// Splits `column = value` (either operand order) into its column and bound value.
fn column_equality(expr: &Expr, params: &[Value]) -> Option<(String, serde_json::Value)> {
    let Expr::Binary {
        left,
        op: BinaryOp::Eq,
        right,
    } = expr
    else {
        return None;
    };
    let ((Expr::Column(field), literal) | (literal, Expr::Column(field))) =
        (left.as_ref(), right.as_ref())
    else {
        return None;
    };
    let value = expression_literal(literal, params)?;
    (!value.is_null()).then(|| (crate::catalog::local_name(field), value))
}

fn identity_key(expr: &Expr, params: &[Value]) -> Option<String> {
    let (field, value) = column_equality(expr, params)?;
    if !is_row_identity_column(&field) {
        return None;
    }
    match value {
        serde_json::Value::String(id) => Some(id),
        _ => None,
    }
}

/// An equality whose value has the exact JSON shape of the column's storage, so a
/// key probe cannot disagree with the SQL comparison the filter applies.
fn indexable_equality(
    cassie: &Cassie,
    request: &DmlRowRequest<'_>,
    expr: &Expr,
) -> Option<(String, serde_json::Value)> {
    let (field, value) = column_equality(expr, request.params)?;
    let shape_matches = match cassie.catalog.field_type(request.table, &field)? {
        DataType::SmallInt | DataType::Int | DataType::BigInt => value.is_i64(),
        DataType::Text | DataType::Varchar { .. } => value.is_string(),
        DataType::Boolean => value.is_boolean(),
        DataType::Float => value.is_number(),
        _ => false,
    };
    shape_matches.then_some((field, value))
}
