//! Range reads on the second key of a scalar index whose leading key the filter
//! leaves open.
//!
//! The leading key is NOT NULL, so every matching row sits under one of its
//! distinct values. The read finds each value with a one-entry index probe past
//! the previous one, then runs the ordinary prefix-and-range scan beneath it.
//! A read over too many leading values declines, and the caller runs the scan.

use super::{
    check_timeout, Cassie, CassieSession, QueryError, QueryExecutionControls, ScalarIndexReadSpec,
};
use cassie_core::request::RequestMemoryReservation;
use cassie_storage::adapter::{
    QueryStorageRequest, ScalarIndexBound, ScalarIndexScanHit, ScalarIndexScanRequest,
};

/// The most distinct leading values a suffix range read will visit. Past it the
/// per-value seeks cost more than the scan they replace.
pub(super) const MAX_LEADING_VALUES: usize = 64;

/// The hits of every leading value's range, in leading-key order, and the
/// reservations that keep them charged.
pub(super) type SuffixRangeHits = (Vec<ScalarIndexScanHit>, Vec<RequestMemoryReservation>);

/// Reads the hits for `spec`, or returns `None` when the read must decline.
pub(super) fn suffix_range_hits(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    spec: &ScalarIndexReadSpec,
    controls: &QueryExecutionControls,
) -> Result<Option<SuffixRangeHits>, QueryError> {
    let Some(leading_field) = spec.index.normalized_fields().first().cloned() else {
        return Ok(None);
    };
    let leading_key = crate::sql::ColumnIdentifierPath::stored_field_key(&leading_field);
    if !spec.timestamp_fields.is_empty()
        || !matches!(
            super::super::index_probe_canonicalization::probe_field_type(
                cassie,
                &spec.collection,
                &leading_key,
            ),
            Some(
                crate::types::DataType::SmallInt
                    | crate::types::DataType::Int
                    | crate::types::DataType::BigInt
            )
        )
    {
        return Ok(None);
    }

    let storage = controls.storage_request();
    let mut hits = Vec::new();
    let mut reservations = Vec::new();
    let mut previous: Option<i64> = None;
    for visited in 0.. {
        check_timeout(controls)?;
        let next = ScalarIndexScanRequest {
            equality_prefix: Vec::new(),
            lower_bound: previous.map(|value| ScalarIndexBound {
                value: serde_json::Value::from(value),
                inclusive: false,
            }),
            upper_bound: None,
            reverse: false,
            limit: Some(1),
        };
        let first = cassie
            .midge
            .scan_scalar_index_controlled(&spec.index, &next, &storage)?;
        let (first, _first_memory) = first.into_parts();
        let Some(first) = first.first() else {
            break;
        };
        if visited == MAX_LEADING_VALUES {
            return Ok(None);
        }
        let Some(document) = cassie
            .get_document_for_session(session, &spec.collection, &first.id)
            .map_err(|error| QueryError::General(error.to_string()))?
        else {
            return Ok(None);
        };
        let Some(value) = document
            .payload
            .get(&leading_key)
            .and_then(serde_json::Value::as_i64)
        else {
            return Ok(None);
        };
        let range = ScalarIndexScanRequest {
            equality_prefix: vec![serde_json::Value::from(value)],
            ..spec.request.clone()
        };
        let part = cassie
            .midge
            .scan_scalar_index_controlled(&spec.index, &range, &storage)?;
        let (part, memory) = part.into_parts();
        hits.extend(part);
        reservations.push(memory);
        previous = Some(value);
    }
    Ok(Some((hits, reservations)))
}
