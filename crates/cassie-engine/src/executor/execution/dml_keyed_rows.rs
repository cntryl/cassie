//! Row selection for single-table UPDATE and DELETE.
//!
//! A `WHERE` clause with a `_id = value` conjunct, or with `column = value`
//! conjuncts over scalar-indexed columns, names a bounded candidate set. An exact
//! composite prefix can merge committed hits with the captured staged row changes.
//! The caller still applies the full original filter to each fetched row.

use std::collections::{BTreeSet, HashMap};

use super::super::scalar_equality_probe::{
    expression_literal, probe_scalar_equality, probe_scalar_index_prefixes,
    ControlledScalarCandidates,
};
use super::{
    batch, check_timeout, ensure_query_memory_budget, scan, BatchRow, Cassie, CassieSession,
    CollectionSchema, Expr, QueryError, QueryExecutionControls, Value,
};
use crate::app::{StagedWriteSnapshot, TransactionRowChange};
use crate::catalog::{collections::CollectionStorageMode, IndexMeta};
use crate::runtime::accounted::{json, AccountedVec};
use crate::sql::{ast::BinaryOp, ColumnIdentifierPath};
use crate::types::row_identity::is_row_identity_column;
use crate::types::DataType;

#[path = "dml_keyed_rows/staged_prefix.rs"]
mod staged_prefix;
use staged_prefix::Key as StagedKey;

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
    let schema = target_schema(request)?;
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
    fetch_admitted_rows(request, &schema, ids, &controls)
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
    let Some(filter) = request.filter else {
        return Ok(None);
    };
    let cassie = request.cassie;
    let Some(schema) = cassie.catalog.get_schema(request.table) else {
        return Ok(None);
    };
    let storage_mode = cassie.catalog.collection_storage_mode(request.table);
    if storage_mode.is_some_and(CollectionStorageMode::uses_column_store_storage) {
        return Ok(None);
    }
    if let Some(staged) = request
        .session
        .map(|session| session.staged_write_snapshot(request.table))
        .filter(|snapshot| !snapshot.is_empty())
    {
        if storage_mode != Some(CollectionStorageMode::RowStore) {
            return Ok(None);
        }
        check_timeout(controls)?;
        let matches_statement = {
            let _relation_scratch = controls.reserve_query_memory(
                scan::identifier_scratch_bytes(request.table.len(), Some(&schema))?,
            )?;
            has_matching_statement(request, controls)
        };
        return if matches_statement {
            staged_keyed_rows(request, &schema, filter, &staged, controls)
        } else {
            Ok(None)
        };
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
        .filter_map(|expr| indexable_equality(cassie, request, expr))
        .collect::<Vec<_>>();
    let use_composite = storage_mode == Some(CollectionStorageMode::RowStore)
        && has_matching_statement(request, controls);
    committed_scalar_rows(request, &schema, equalities, use_composite, controls)
}

fn committed_scalar_rows(
    request: &DmlRowRequest<'_>,
    schema: &CollectionSchema,
    equalities: Vec<IndexedEquality<'_>>,
    use_composite: bool,
    controls: &QueryExecutionControls,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let mut probes = Vec::new();
    let covered = if let Some((index, prefix)) = use_composite
        .then(|| composite_equality_prefix(request, &equalities))
        .flatten()
    {
        let probe = probe_composite_prefix(request, &index, &equalities, &prefix, controls)?;
        if probe.ids.is_empty() {
            return Ok(Some(Vec::new()));
        }
        probes.push(probe);
        prefix
    } else {
        Vec::new()
    };
    for (position, equality) in equalities.into_iter().enumerate() {
        if covered.contains(&position) {
            continue;
        }
        if let Some(candidates) = probe_scalar_equality(
            request.cassie,
            request.session,
            request.table,
            (&equality.field, equality.value),
            controls,
        )? {
            probes.push(candidates);
        }
    }
    let Some((first, rest)) = probes.split_first() else {
        return Ok(None);
    };
    let ids = intersect_ids(first, rest, controls)?;
    let (mut ids, _id_memory) = ids.into_parts();
    // Scans yield rows in key order; keep that order for RETURNING and triggers.
    ids.sort_unstable();
    fetch_rows(request, schema, ids.iter().copied(), controls, false)
}

fn has_matching_statement(request: &DmlRowRequest<'_>, controls: &QueryExecutionControls) -> bool {
    // Legacy unqualified collections are stored in the instance's default
    // database, even when the requesting session has a database of its own.
    let database = crate::catalog::relation_database_name(request.table);
    let database = database
        .as_deref()
        .unwrap_or(&request.cassie.default_database);
    controls.statement_read().is_some_and(|owner| {
        owner.matches(&request.cassie.midge, database)
            && request.session.is_none_or(|session| {
                owner
                    .overlay()
                    .is_some_and(|overlay| overlay.matches_session(session))
            })
    })
}

fn staged_keyed_rows(
    request: &DmlRowRequest<'_>,
    schema: &CollectionSchema,
    filter: &Expr,
    staged: &StagedWriteSnapshot,
    controls: &QueryExecutionControls,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let Some(prefix) = staged_prefix::select(request, schema, filter, controls)? else {
        return Ok(None);
    };
    let keys = prefix.keys.as_slice();
    let probe = {
        let _key_scratch =
            staged_prefix::reserve_probe_key_scratch(keys.iter().map(|key| key.value), controls)?;
        let mut values = AccountedVec::try_new(controls)?;
        for key in keys {
            check_timeout(controls)?;
            values.try_push_with(key.value.retained_bytes(), || key.value.materialize())?;
        }
        let (values, _keys_memory) = values.into_parts();
        probe_scalar_index_prefixes(request.cassie, &prefix.index, [values], controls)?
    };
    fetch_staged_composite_rows(request, schema, &probe, keys, staged, controls)
}

// Index hits belong to the committed statement view. Changes replace any hit;
// only staged rows matching the selected prefix need a full point fetch.
fn fetch_staged_composite_rows(
    request: &DmlRowRequest<'_>,
    schema: &CollectionSchema,
    probe: &ControlledScalarCandidates,
    prefix: &[StagedKey<'_>],
    snapshot: &StagedWriteSnapshot,
    controls: &QueryExecutionControls,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let mut visible_ids = AccountedVec::try_new(controls)?;
    for id in &probe.ids {
        check_timeout(controls)?;
        if !snapshot.ordered_changes().contains_key(id) {
            visible_ids.try_push_with(0, || id.as_str())?;
        }
    }
    let mut fields = AccountedVec::try_new(controls)?;
    for equality in prefix {
        fields.try_push_with(equality.field.len(), || equality.field.to_owned())?;
    }
    let (fields, field_memory) = fields.into_parts();
    for (id, change) in snapshot.ordered_changes() {
        check_timeout(controls)?;
        let TransactionRowChange::Upsert(payload) = change else {
            continue;
        };
        if staged_matches_prefix(request, schema, prefix, &fields, (id, payload), controls)? {
            visible_ids.try_push_with(0, || id.as_str())?;
        }
    }
    drop((fields, field_memory));
    let (mut visible_ids, _id_memory) = visible_ids.into_parts();
    visible_ids.sort_unstable();
    fetch_rows(
        request,
        schema,
        visible_ids.iter().copied(),
        controls,
        false,
    )
}

fn staged_matches_prefix(
    request: &DmlRowRequest<'_>,
    schema: &CollectionSchema,
    prefix: &[StagedKey<'_>],
    fields: &[String],
    (id, payload): (&str, &serde_json::Value),
    controls: &QueryExecutionControls,
) -> Result<bool, QueryError> {
    let (_row_memory, row) = scan::own_projected_document(id, payload, fields, schema, controls)?;
    // Evaluating a qualified reference can require more identifier scratch than
    // projecting the same key under its local stored name.
    let reference_width = prefix
        .iter()
        .map(|key| key.reference.len())
        .max()
        .unwrap_or_default();
    let _lookup_scratch = controls.reserve_query_memory(scan::identifier_scratch_bytes(
        reference_width,
        Some(schema),
    )?)?;
    let functions = HashMap::new();
    for equality in prefix {
        let memory = super::filter::EvaluationMemory::new(controls)?;
        let value = super::filter::evaluate_source_argument(
            &row,
            equality.expr,
            request.params,
            &functions,
            request.session,
            controls,
            &memory,
        )?;
        if !matches!(value, Value::Bool(true)) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn probe_composite_prefix(
    request: &DmlRowRequest<'_>,
    index: &IndexMeta,
    equalities: &[IndexedEquality<'_>],
    prefix: &[usize],
    controls: &QueryExecutionControls,
) -> Result<ControlledScalarCandidates, QueryError> {
    use super::super::index_probe_canonicalization::canonicalize_index_probe_value;

    let mut values = AccountedVec::try_new(controls)?;
    for &position in prefix {
        check_timeout(controls)?;
        let equality = &equalities[position];
        values.try_push_with(json::retained_bytes(&equality.value)?, || {
            let mut value = equality.value.clone();
            canonicalize_index_probe_value(
                request.cassie,
                request.table,
                equality.reference,
                &mut value,
            );
            value
        })?;
    }
    let (values, _keys_memory) = values.into_parts();
    probe_scalar_index_prefixes(request.cassie, index, [values], controls)
}

fn composite_equality_prefix(
    request: &DmlRowRequest<'_>,
    equalities: &[IndexedEquality<'_>],
) -> Option<(IndexMeta, Vec<usize>)> {
    use super::super::index_probe_canonicalization::probe_comparison_is_exact;

    let cassie = request.cassie;
    let table = request.table;
    if equalities.len() < 2 {
        return None;
    }
    cassie
        .catalog
        .list_query_indexes(table)
        .iter()
        .filter(|index| eligible_composite_index(request, index))
        .filter_map(|index| {
            let prefix = index
                .normalized_fields()
                .iter()
                .map_while(|indexed| {
                    let indexed = ColumnIdentifierPath::stored_field_key(indexed);
                    let position = equalities.iter().position(|equality| {
                        indexed == ColumnIdentifierPath::reference_field_key(&equality.field)
                            && indexed
                                == ColumnIdentifierPath::reference_field_key(equality.reference)
                    })?;
                    let equality = &equalities[position];
                    let field = equality.reference;
                    let value = &equality.value;
                    (probe_comparison_is_exact(cassie, table, field, value)
                        && super::super::index_read::signed_zero_probe_counterpart(
                            cassie, table, field, value,
                        )
                        .is_none())
                    .then_some(position)
                })
                .collect::<Vec<_>>();
            (prefix.len() >= 2).then(|| (index.clone(), prefix))
        })
        .max_by_key(|(_, prefix)| prefix.len())
}

fn eligible_composite_index(request: &DmlRowRequest<'_>, index: &IndexMeta) -> bool {
    let cassie = request.cassie;
    index.fields.len() >= 2
        && index.kind == crate::catalog::IndexKind::Scalar
        && index.predicate.is_none()
        && index.access_method() == "btree"
        && super::super::index_read::index_trailing_keys_not_null(cassie, request.table, index)
        && request
            .session
            .is_none_or(|session| session.transaction_index_visible(index, &cassie.catalog))
}

fn intersect_ids<'a>(
    first: &'a ControlledScalarCandidates,
    rest: &[ControlledScalarCandidates],
    controls: &QueryExecutionControls,
) -> Result<AccountedVec<&'a str>, QueryError> {
    let mut ids = AccountedVec::try_new(controls)?;
    for id in &first.ids {
        check_timeout(controls)?;
        if rest.iter().all(|other| other.ids.contains(id)) {
            ids.try_push_with(0, || id.as_str())?;
        }
    }
    Ok(ids)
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

/// Borrows the operands of `column = value` in either order.
fn equality_parts(expr: &Expr) -> Option<(&str, &Expr)> {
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
    Some((field.as_str(), literal))
}

fn column_equality<'a>(expr: &'a Expr, params: &[Value]) -> Option<(&'a str, serde_json::Value)> {
    let (field, literal) = equality_parts(expr)?;
    let value = expression_literal(literal, params)?;
    (!value.is_null()).then_some((field, value))
}

fn identity_key(expr: &Expr, params: &[Value]) -> Option<String> {
    let (field, value) = column_equality(expr, params)?;
    if !is_row_identity_column(&crate::catalog::local_name(field)) {
        return None;
    }
    match value {
        serde_json::Value::String(id) => Some(id),
        _ => None,
    }
}

struct IndexedEquality<'a> {
    field: String,
    reference: &'a str,
    value: serde_json::Value,
}

/// An equality whose value has the exact JSON shape of the column's storage, so a
/// key probe cannot disagree with the SQL comparison the filter applies.
fn indexable_equality<'a>(
    cassie: &Cassie,
    request: &DmlRowRequest<'_>,
    expr: &'a Expr,
) -> Option<IndexedEquality<'a>> {
    let (reference, value) = column_equality(expr, request.params)?;
    let field = crate::catalog::local_name(reference);
    let shape_matches = match cassie.catalog.field_type(request.table, &field)? {
        DataType::SmallInt | DataType::Int | DataType::BigInt => value.is_i64(),
        DataType::Text | DataType::Varchar { .. } => value.is_string(),
        DataType::Boolean => value.is_boolean(),
        DataType::Float => value.is_number(),
        _ => false,
    };
    shape_matches.then_some(IndexedEquality {
        field,
        reference,
        value,
    })
}
