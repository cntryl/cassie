//! Equality probes over eligible scalar indexes, shared by indexed full-text reads
//! and keyed UPDATE/DELETE row lookups.

use super::{Cassie, CassieSession, Expr, HashSet, QueryError, Value};
use crate::catalog::CatalogQueryIndexes;
use cassie_core::request::accounted::AccountedVec;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_storage::adapter::{ScalarIndexScanHit, ScalarIndexScanRequest};

/// Row ids returned by a scalar index probe, with the memory that holds them.
#[derive(Default)]
pub(super) struct ControlledScalarCandidates {
    pub(super) ids: HashSet<String>,
    pub(super) memory: Vec<QueryMemoryReservation>,
}

impl ControlledScalarCandidates {
    pub(super) fn of_hits(
        hits: AccountedVec<ScalarIndexScanHit>,
        controls: &QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        let (hits, hit_memory) = hits.into_parts();
        let retained_bytes = hits.iter().fold(0usize, |bytes, hit| {
            bytes.saturating_add(Self::id_bytes(&hit.id))
        });
        let id_memory = controls.reserve_query_memory(retained_bytes)?;
        Ok(Self {
            ids: hits.into_iter().map(|hit| hit.id).collect(),
            memory: vec![QueryMemoryReservation::from_core(hit_memory), id_memory],
        })
    }

    /// What it takes to retain `id`.
    pub(super) fn id_bytes(id: &str) -> usize {
        id.len()
            .saturating_add(std::mem::size_of::<String>())
            .saturating_add(3 * std::mem::size_of::<usize>())
    }

    pub(super) fn add(&mut self, other: Self) {
        self.ids.extend(other.ids);
        self.memory.extend(other.memory);
    }

    pub(super) fn keep_common(&mut self, other: &Self) {
        self.ids.retain(|id| other.ids.contains(id));
    }
}

/// Probes the eligible scalar index of `field` for rows whose key equals `value`.
///
/// Returns `None` when no index can answer the comparison exactly.
pub(super) fn probe_scalar_equality(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    collection: &str,
    (field, mut value): (&str, serde_json::Value),
    controls: &QueryExecutionControls,
) -> Result<Option<ControlledScalarCandidates>, QueryError> {
    if !super::index_probe_canonicalization::probe_comparison_is_exact(
        cassie, collection, field, &value,
    ) {
        return Ok(None);
    }
    let Some(index) = cassie
        .catalog
        .list_query_indexes(collection)
        .iter()
        .find(|index| {
            index.kind == crate::catalog::IndexKind::Scalar
                && index.predicate.is_none()
                && index.normalized_fields().first().is_some_and(|indexed| {
                    crate::sql::ColumnIdentifierPath::reference_matches_stored(field, indexed)
                })
                && super::index_read::index_trailing_keys_not_null(cassie, collection, index)
        })
        .cloned()
    else {
        return Ok(None);
    };
    if session.is_some_and(|session| !session.transaction_index_visible(&index, &cassie.catalog)) {
        return Ok(None);
    }
    let signed_zero_counterpart =
        super::index_read::signed_zero_probe_counterpart(cassie, collection, field, &value);
    super::index_probe_canonicalization::canonicalize_index_probe_value(
        cassie, collection, field, &mut value,
    );
    let mut probe_values = vec![value];
    if let Some(mut counterpart) = signed_zero_counterpart {
        super::index_probe_canonicalization::canonicalize_index_probe_value(
            cassie,
            collection,
            field,
            &mut counterpart,
        );
        probe_values.push(counterpart);
    }
    probe_scalar_index_prefixes(
        cassie,
        session,
        &index,
        probe_values.into_iter().map(|value| vec![value]),
        controls,
    )
    .map(Some)
}

fn probe_scalar_index_prefixes(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    index: &crate::catalog::IndexMeta,
    prefixes: impl IntoIterator<Item = Vec<serde_json::Value>>,
    controls: &QueryExecutionControls,
) -> Result<ControlledScalarCandidates, QueryError> {
    let mut candidates = ControlledScalarCandidates::default();
    for equality_prefix in prefixes {
        let hits = cassie.scan_index(
            session,
            &index.collection,
            index,
            &ScalarIndexScanRequest {
                equality_prefix,
                ..ScalarIndexScanRequest::default()
            },
            controls,
        )?;
        candidates.add(ControlledScalarCandidates::of_hits(hits, controls)?);
    }
    Ok(candidates)
}

/// The JSON form of a literal or bound parameter, when it has one.
pub(super) fn expression_literal(expr: &Expr, params: &[Value]) -> Option<serde_json::Value> {
    match expr {
        Expr::StringLiteral(value) => Some(serde_json::Value::String(value.clone())),
        Expr::NumberLiteral(value) => serde_json::Number::from_f64(*value).map(Into::into),
        Expr::IntegerLiteral(value) => Some(serde_json::Value::Number((*value).into())),
        Expr::BoolLiteral(value) => Some(serde_json::Value::Bool(*value)),
        Expr::Null => Some(serde_json::Value::Null),
        Expr::Param(index) => params.get(*index).and_then(value_literal),
        _ => None,
    }
}

fn value_literal(value: &Value) -> Option<serde_json::Value> {
    match value {
        Value::Null => Some(serde_json::Value::Null),
        Value::Bool(value) => Some(serde_json::Value::Bool(*value)),
        Value::Int64(value) => Some(serde_json::Value::Number((*value).into())),
        Value::Float64(value) => serde_json::Number::from_f64(*value).map(Into::into),
        Value::String(value) => Some(serde_json::Value::String(value.clone())),
        Value::Json(value) => Some(value.clone()),
        Value::Typed(value) => Some(value.to_json()),
        Value::Vector(_) | Value::Array(_) => None,
    }
}
