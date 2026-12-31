use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// Holds the 256 rows that one scheduled retention batch deletes, with their
/// grouping and aggregate columns.
const MAX_ROLLUP_CHANGE_REPORT_BYTES: usize = 128 * 1024;
const PROJECTED_ENTRY_BYTES: usize = std::mem::size_of::<(String, Value)>();

#[derive(Debug, Clone, Default)]
pub struct RollupSourceChangeReport {
    pub rows: Vec<RollupSourceRowChange>,
    pub exceeded_limit: bool,
    retained_bytes: usize,
}

#[derive(Debug, Clone)]
pub struct RollupSourceRowChange {
    pub before: Option<Map<String, Value>>,
    pub after: Option<Map<String, Value>>,
}

impl RollupSourceChangeReport {
    pub fn record(&mut self, before: Option<&Value>, after: Option<&Value>, fields: &[String]) {
        if self.exceeded_limit {
            return;
        }
        let Some(before_bytes) =
            projected_payload_size_within(before, fields, MAX_ROLLUP_CHANGE_REPORT_BYTES)
        else {
            self.exceed_limit();
            return;
        };
        let Some(after_bytes) =
            projected_payload_size_within(after, fields, MAX_ROLLUP_CHANGE_REPORT_BYTES)
        else {
            self.exceed_limit();
            return;
        };
        let Some(row_bytes) = before_bytes.checked_add(after_bytes) else {
            self.exceed_limit();
            return;
        };
        let previous_capacity_bytes = self
            .rows
            .capacity()
            .checked_mul(std::mem::size_of::<RollupSourceRowChange>());
        let Some(previous_capacity_bytes) = previous_capacity_bytes else {
            self.exceed_limit();
            return;
        };
        let Some(existing_content_bytes) = self.retained_bytes.checked_sub(previous_capacity_bytes)
        else {
            self.exceed_limit();
            return;
        };
        if self.rows.try_reserve_exact(1).is_err() {
            self.exceed_limit();
            return;
        }
        let Some(capacity_bytes) = self
            .rows
            .capacity()
            .checked_mul(std::mem::size_of::<RollupSourceRowChange>())
        else {
            self.exceed_limit();
            return;
        };
        let Some(total_bytes) = existing_content_bytes
            .checked_add(row_bytes)
            .and_then(|bytes| bytes.checked_add(capacity_bytes))
        else {
            self.exceed_limit();
            return;
        };
        if total_bytes > MAX_ROLLUP_CHANGE_REPORT_BYTES {
            self.exceed_limit();
            return;
        }
        let before = before.map(|payload| clone_projected_payload(payload, fields));
        let after = after.map(|payload| clone_projected_payload(payload, fields));
        let row = RollupSourceRowChange { before, after };
        self.rows.push(row);
        self.retained_bytes = total_bytes;
    }

    fn exceed_limit(&mut self) {
        self.rows = Vec::new();
        self.retained_bytes = 0;
        self.exceeded_limit = true;
    }
}

fn projected_payload_size_within(
    payload: Option<&Value>,
    fields: &[String],
    maximum_bytes: usize,
) -> Option<usize> {
    let bytes = projected_payload_size(payload, fields)?;
    (bytes <= maximum_bytes).then_some(bytes)
}

fn projected_payload_size(payload: Option<&Value>, fields: &[String]) -> Option<usize> {
    let Some(payload) = payload else {
        return Some(0);
    };
    let source = payload.as_object()?;
    // The cap bounds logical report content: one map entry per selected field
    // plus its owned key and scalar bytes. Allocator slack inside the map's
    // nodes is deliberately excluded so admission does not depend on packing.
    let mut bytes = 0usize;
    for field in fields {
        let value = source.get(field).unwrap_or(&Value::Null);
        bytes = bytes
            .checked_add(PROJECTED_ENTRY_BYTES)?
            .checked_add(field.len())?
            .checked_add(scalar_value_bytes(value)?)?;
    }
    Some(bytes)
}

/// Copies the selected fields, as NULL where the row has no value, so that a
/// reader can tell it from a field that was not selected. The size preflight has already rejected
/// payloads that are not objects, so a non-object projects to an empty map.
fn clone_projected_payload(payload: &Value, fields: &[String]) -> Map<String, Value> {
    let mut projected = Map::new();
    if let Some(source) = payload.as_object() {
        for field in fields {
            let value = source.get(field).cloned().unwrap_or_default();
            projected.insert(field.clone(), value);
        }
    }
    projected
}

fn scalar_value_bytes(value: &Value) -> Option<usize> {
    match value {
        Value::Null | Value::Bool(_) => Some(std::mem::size_of::<Value>()),
        Value::Number(number) => Some(number.to_string().len()),
        Value::String(value) => Some(value.len()),
        Value::Array(_) | Value::Object(_) => None,
    }
}

#[derive(Debug, Default)]
pub struct DocumentWriteBatchReport {
    pub relation_id: u64,
    pub ids: Vec<String>,
    pub changed_ids: Vec<String>,
    pub row_delta: i64,
    pub stats: crate::operation_stats::ProjectionWriteStats,
    pub data_epoch: Option<u64>,
    /// Generation advanced by this collection's acknowledged source write.
    pub collection_generation: Option<u64>,
    /// Native database family of the acknowledged autocommit COPY batch.
    #[doc(hidden)]
    pub copy_source_family: Option<u32>,
    pub rollup_changes: RollupSourceChangeReport,
    /// The owning batch was confirmed by a native local buffered commit.
    /// Staged overlays and suppressed publications never set this receipt.
    pub native_buffered_commit: bool,
    /// A confirmed local Buffered write whose only outstanding work is owned hash debt.
    pub hash_only_post_commit: bool,
}

impl DocumentWriteBatchReport {
    pub(super) fn has_changes(&self) -> bool {
        self.stats.row_puts > 0
            || self.stats.row_deletes > 0
            || self.stats.index_puts > 0
            || self.stats.index_deletes > 0
            || self.stats.metadata_puts > 0
            || self.stats.metadata_deletes > 0
    }
}

pub(super) fn stamp_copy_family(
    mut reports: BTreeMap<String, DocumentWriteBatchReport>,
    family: Option<u32>,
) -> BTreeMap<String, DocumentWriteBatchReport> {
    if let Some(family) = family {
        for report in reports.values_mut() {
            report.copy_source_family = Some(family);
        }
    }
    reports
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod tests;
