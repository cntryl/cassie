//! Shared deterministic post-index update result and SQL contract.

use cassie::types::{Value, Vector};
use serde_json::{json, Value as Json};
use std::ops::Range;

const FRACTION_DENOMINATOR: usize = 100;
pub(super) const MAX_BATCH_ROWS: usize = 100;
pub(super) const TABLE: &str = "embedding_docs";

pub(crate) struct Stats {
    pub(super) document_count: usize,
    pub(super) row_count: usize,
    pub(super) elapsed_ms: f64,
    pub(super) vector_sha256: String,
    pub(super) updated_documents_sha256: String,
}

fn lossy(value: usize) -> f64 {
    f64::from(u32::try_from(value).unwrap_or(u32::MAX))
}

/// Select a stable, evenly spaced one-percent sample including endpoints where possible.
#[must_use]
pub(super) fn ordinals(document_count: usize) -> Vec<usize> {
    let selected_count = document_count.div_ceil(FRACTION_DENOMINATOR);
    if selected_count <= 1 {
        return (document_count > 0).then_some(0).into_iter().collect();
    }
    (0..selected_count)
        .map(|index| index * (document_count - 1) / (selected_count - 1))
        .collect()
}

/// Divide selected rows into bounded, contiguous statement batches.
#[must_use]
pub(super) fn batch_ranges(row_count: usize) -> Vec<Range<usize>> {
    (0..row_count)
        .step_by(MAX_BATCH_ROWS)
        .map(|start| start..(start + MAX_BATCH_ROWS).min(row_count))
        .collect()
}

/// Build an update keyed by the ordinal-string `_id` values used during ingestion.
pub(super) fn statement(
    table: &str,
    ordinals: &[usize],
    vectors: &[Vec<f32>],
) -> Result<(String, Vec<Value>), String> {
    if ordinals.len() != vectors.len() {
        return Err("post-index update ordinal/vector count mismatch".to_string());
    }
    let mut clauses = Vec::with_capacity(ordinals.len());
    let mut ids = Vec::with_capacity(ordinals.len());
    let mut params = Vec::with_capacity(ordinals.len() * 2);
    for (index, (ordinal, vector)) in ordinals.iter().zip(vectors).enumerate() {
        let id_parameter = index * 2 + 1;
        let vector_parameter = id_parameter + 1;
        clauses.push(format!("WHEN ${id_parameter} THEN ${vector_parameter}"));
        ids.push(format!("${id_parameter}"));
        params.push(Value::String(ordinal.to_string()));
        params.push(Value::Vector(Vector::new(vector.clone())));
    }
    let sql = format!(
        "UPDATE {table} SET embedding = CASE _id {} ELSE embedding END WHERE _id IN ({}) RETURNING _id",
        clauses.join(" "),
        ids.join(", ")
    );
    Ok((sql, params))
}

pub(super) fn attach(report: &mut Json, stats: &Stats) {
    report["post_index_update"] = json!({
        "selection": "endpoint_inclusive_evenly_spaced_ceil_1_percent",
        "target_fraction_percent": 1,
        "document_count": stats.document_count,
        "fraction_percent": if stats.document_count == 0 {
            0.0
        } else {
            lossy(stats.row_count) * 100.0 / lossy(stats.document_count)
        },
        "row_count": stats.row_count,
        "elapsed_ms": stats.elapsed_ms,
        "vector_sha256": stats.vector_sha256,
        "updated_documents_sha256": stats.updated_documents_sha256,
    });
}
