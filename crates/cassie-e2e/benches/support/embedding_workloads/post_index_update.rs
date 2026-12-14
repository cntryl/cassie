//! Shared deterministic post-index update result and SQL contract.

use cassie::app::Cassie;
use cassie::types::{Value, Vector};
use cassie_storage::adapter::NativeMemoryConfiguration;
use serde_json::{json, Value as Json};
use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::ops::Range;
use std::time::Instant;

const FRACTION_DENOMINATOR: usize = 100;
const DEFAULT_BATCH_ROWS: usize = 25;
const MAX_BATCH_ROWS: usize = 500;
pub(super) const TABLE: &str = "embedding_docs";

#[derive(serde::Serialize)]
pub(super) struct Memory {
    pub(super) configured_storage_memory_budget_bytes: Option<usize>,
    pub(super) native_memory_configuration: NativeMemoryConfiguration,
    pub(super) query_memory_budget_bytes: usize,
    pub(super) shared_query_memory_budget_bytes: Option<NonZeroUsize>,
}

#[derive(Debug)]
pub(super) struct Execution {
    pub(super) row_count: usize,
    pub(super) batch_row_cap: usize,
    pub(super) batch_count: usize,
    pub(super) elapsed_ms: f64,
}

pub(crate) struct Stats {
    pub(super) document_count: usize,
    pub(super) memory: Memory,
    pub(super) execution: Execution,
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

/// One fixed policy across all configurations, validated before the first load.
#[derive(Clone, Copy)]
pub(super) struct BatchRows(usize);

impl BatchRows {
    pub(super) fn parse(value: Option<&str>) -> Result<Self, String> {
        let Some(value) = value else {
            return Ok(Self(DEFAULT_BATCH_ROWS));
        };
        match value.parse() {
            Ok(rows @ 1..=MAX_BATCH_ROWS) => Ok(Self(rows)),
            _ => Err(format!(
                "expected an integer from 1 through {MAX_BATCH_ROWS}, got {value:?}"
            )),
        }
    }

    pub(super) fn ranges(self, row_count: usize) -> Vec<Range<usize>> {
        (0..row_count)
            .step_by(self.0)
            .map(|start| start..start.saturating_add(self.0).min(row_count))
            .collect()
    }
}

/// The index metric belongs to the configuration. Preserve the first build refusal.
pub(super) fn create_index(cassie: &Cassie, metric: &str, options: &str) -> Result<(), String> {
    let sql = format!(
        "CREATE INDEX {TABLE}_vec ON {TABLE} USING vector (embedding) WITH (source_field = content, metric = {metric}, {options})"
    );
    cassie
        .execute_sql(&cassie.create_session("root", None), &sql, vec![])
        .map_err(|error| format!("{sql}: SQLSTATE {}: {error}", error.sql_state()))?;
    Ok(())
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
        "UPDATE {table} SET embedding = CASE _id {} ELSE embedding END WHERE _id IN ({}) RETURNING _id, embedding",
        clauses.join(" "),
        ids.join(", ")
    );
    Ok((sql, params))
}

/// UPDATE RETURNING exposes vector columns as JSON arrays of widened f32 components.
/// Preserve signed zero and reject any missing, repeated or misbound row.
pub(super) fn verify(
    rows: &[Vec<Value>],
    ordinals: &[usize],
    vectors: &[Vec<f32>],
) -> Result<(), String> {
    if rows.len() != ordinals.len() || vectors.len() != ordinals.len() {
        return Err(format!(
            "returned {} rows, expected {}",
            rows.len(),
            ordinals.len()
        ));
    }
    let mut expected: BTreeMap<_, _> = ordinals.iter().map(usize::to_string).zip(vectors).collect();
    for row in rows {
        let [Value::String(id), Value::Json(Json::Array(actual))] = row.as_slice() else {
            return Err("expected RETURNING _id, embedding".to_string());
        };
        let target = expected
            .remove(id)
            .ok_or_else(|| format!("unexpected or repeated _id={id}"))?;
        if actual.len() != target.len()
            || !actual.iter().zip(target).all(|(value, component)| {
                value.as_f64().map(f64::to_bits) == Some(f64::from(*component).to_bits())
            })
        {
            return Err(format!("replacement vector mismatch for _id={id}"));
        }
    }
    Ok(())
}

pub(super) fn run(
    cassie: &Cassie,
    ordinals: &[usize],
    vectors: &[Vec<f32>],
    cap: BatchRows,
) -> Result<Execution, String> {
    if ordinals.len() != vectors.len() {
        return Err("phase=post_index_update ordinal/vector count mismatch".to_string());
    }
    let ranges = cap.ranges(ordinals.len());
    let mut execution = Execution {
        row_count: 0,
        batch_row_cap: cap.0,
        batch_count: 0,
        elapsed_ms: 0.0,
    };
    for range in &ranges {
        let context = format!(
            "phase=post_index_update batch={}/{} selected={range:?} batch_row_cap={}",
            execution.batch_count + 1,
            ranges.len(),
            cap.0
        );
        let ids = &ordinals[range.clone()];
        let replacements = &vectors[range.clone()];
        let (sql, params) = statement(TABLE, ids, replacements)
            .map_err(|error| format!("{context} prepare: {error}"))?;
        let started = Instant::now();
        let result = cassie.execute_sql(&cassie.create_session("root", None), &sql, params);
        execution.elapsed_ms += started.elapsed().as_secs_f64() * 1e3;
        let result = result.map_err(|error| {
            format!("{context} execute: SQLSTATE {}: {error}", error.sql_state())
        })?;
        verify(result.rows(), ids, replacements)
            .map_err(|error| format!("{context} verify: {error}"))?;
        execution.row_count += result.rows().len();
        execution.batch_count += 1;
    }
    Ok(execution)
}

pub(super) fn attach(report: &mut Json, stats: &Stats) {
    report["post_index_update"] = json!({
        "selection": "endpoint_inclusive_evenly_spaced_ceil_1_percent",
        "target_fraction_percent": 1,
        "document_count": stats.document_count,
        "fraction_percent": if stats.document_count == 0 {
            0.0
        } else {
            lossy(stats.execution.row_count) * 100.0 / lossy(stats.document_count)
        },
        "row_count": stats.execution.row_count,
        "batch_row_cap": stats.execution.batch_row_cap,
        "batch_count": stats.execution.batch_count,
        "elapsed_ms": stats.execution.elapsed_ms,
        "memory": stats.memory,
        "vector_sha256": stats.vector_sha256,
        "updated_documents_sha256": stats.updated_documents_sha256,
    });
}
