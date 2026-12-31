use cassie_storage::adapter::QueryStorageRequest;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::mem::size_of;

use crate::catalog::{IndexKind, RollupMeta, RollupState};
use crate::runtime::RollupGroupSnapshot;
use crate::sql::ast::Expr;
use crate::sql::ColumnIdentifierPath;
use crate::types::{temporal::parse_timestamp_utc, DataType};
use cassie_maintenance::rollups::group_payload;
use cassie_maintenance::rollups::incremental::{
    self as maintenance, AggregateField, AggregateKind, AggregateSpec, FallbackReason, GroupChange,
    GroupKey, RefreshCheck, StoredAggregate,
};
use cassie_storage::adapter::documents::RollupSourceChangeReport;
use cassie_storage::adapter::time_series_indexes::{
    ControlledTimeSeriesDocumentScanOutcome, RollupSourceRead,
};
use cassie_storage::adapter::{DocumentRef, DocumentWriteOp};

use super::{Cassie, QueryError};
use cassie_runtime::controls::QueryExecutionControls;
use deltas::GroupChanges;

#[path = "incremental/deltas.rs"]
mod deltas;

enum Attempt {
    Refreshed(Vec<RollupGroupSnapshot>),
    Fallback(&'static str),
}

pub(super) fn try_refresh_rollup(
    cassie: &Cassie,
    meta: &RollupMeta,
    report: &RollupSourceChangeReport,
    source: &RollupSourceRead<'_>,
    controls: &QueryExecutionControls,
) -> Result<bool, QueryError> {
    if let Some(reason) = maintenance::fallback_reason(RefreshCheck::ChangeReport {
        row_count: report.rows.len(),
        exceeded_limit: report.exceeded_limit,
    }) {
        cassie
            .runtime
            .record_incremental_rollup_fallback(reason.as_str());
        return Ok(false);
    }
    let attempt = try_refresh_rollup_inner(cassie, meta, report, source, controls)?;
    match attempt {
        Attempt::Refreshed(groups) => {
            cassie.runtime.record_incremental_rollup_groups(groups);
            Ok(true)
        }
        Attempt::Fallback(reason) => {
            cassie.runtime.record_incremental_rollup_fallback(reason);
            Ok(false)
        }
    }
}

fn try_refresh_rollup_inner(
    cassie: &Cassie,
    meta: &RollupMeta,
    report: &RollupSourceChangeReport,
    source: &RollupSourceRead<'_>,
    controls: &QueryExecutionControls,
) -> Result<Attempt, QueryError> {
    let metadata_check = RefreshCheck::RollupMetadata {
        version_current: meta.version == RollupMeta::CURRENT_VERSION,
        output_key_current: meta.output_key_format == RollupMeta::CURRENT_OUTPUT_KEY_FORMAT,
        ready: meta.state == RollupState::Ready,
        lag_rows: meta.refresh_cursor.lag_rows,
    };
    if let Some(reason) = maintenance::fallback_reason(metadata_check) {
        return Ok(Attempt::Fallback(reason.as_str()));
    }
    let current_generation = source.generation();
    if !source.matches_rollup(meta)? {
        return Ok(Attempt::Fallback("rollup-definition-changed"));
    }
    if let Some(reason) = maintenance::fallback_reason(RefreshCheck::SourceGeneration {
        cursor_generation: meta.refresh_cursor.source_generation,
        current_generation,
    }) {
        return Ok(Attempt::Fallback(reason.as_str()));
    }
    let Some(index) = matching_index(cassie, meta) else {
        return Ok(Attempt::Fallback(
            FallbackReason::MatchingIndexUnavailable.as_str(),
        ));
    };
    let Some(aggregates) = supported_aggregates(cassie, meta) else {
        return Ok(Attempt::Fallback(
            FallbackReason::UnsupportedRollupDefinition.as_str(),
        ));
    };
    let Some(groups) = affected_groups(report, meta) else {
        return Ok(Attempt::Fallback(
            FallbackReason::AffectedGroupLimit.as_str(),
        ));
    };
    let _group_memory = controls.reserve_query_memory(groups.retained_bytes())?;
    if let Some(reason) = maintenance::fallback_reason(RefreshCheck::AffectedGroups {
        has_groups: !groups.is_empty(),
    }) {
        return Ok(Attempt::Fallback(reason.as_str()));
    }
    let changes = GroupChanges::collect(cassie, meta, report, &groups, &aggregates, controls)?;
    refresh_selected_groups(
        RefreshContext {
            cassie,
            meta,
            index: &index,
            source,
            aggregates: &aggregates,
            changes: changes.as_ref(),
            controls,
        },
        &groups,
    )
}

fn matching_index(cassie: &Cassie, meta: &RollupMeta) -> Option<crate::catalog::IndexMeta> {
    let width = bucket_seconds(meta)?;
    if meta.origin.is_some() || meta.filter_expr.is_some() {
        return None;
    }
    match (width, meta.group_keys.len()) {
        (maintenance::DAILY_BUCKET_SECONDS, 1) | (3_600, 1 | 2) => {}
        _ => return None,
    }
    let schema = cassie.midge.collection_schema(&meta.source_collection)?;
    // The rollup names its columns as SQL references do, and the index as the
    // schema does.
    let named = |reference: &str| {
        schema
            .fields
            .iter()
            .find(|field| ColumnIdentifierPath::reference_matches_stored(reference, &field.name))
    };
    let timestamp = named(&meta.timestamp_field)?;
    // NOT NULL is a catalog constraint; the stored field schema stays nullable.
    let not_null = cassie.catalog.not_null_fields(&meta.source_collection);
    let is_not_null = |name: &str| not_null.contains(&ColumnIdentifierPath::stored_field_key(name));
    if !is_not_null(&timestamp.name)
        || !matches!(
            &timestamp.data_type,
            DataType::Timestamp
                | DataType::Extended(crate::types::extended::ExtendedType::TimestampTz { .. })
        )
        || !meta.group_keys.iter().all(|group_key| {
            named(group_key)
                .is_some_and(|field| is_not_null(&field.name) && field.data_type == DataType::Text)
        })
    {
        return None;
    }
    // The option of the index does not keep the quotes of a name.
    let is_partitioned_by = |option: &str, group_key: &str| {
        let exact = schema.fields.iter().find(|field| field.name == option);
        exact.or_else(|| named(option)).map(|field| &field.name)
            == named(group_key).map(|field| &field.name)
    };
    cassie
        .catalog
        .list_indexes(&meta.source_collection)
        .into_iter()
        .find(|index| {
            index.kind == IndexKind::TimeSeries
                && index.field == timestamp.name
                && index.options.get("bucket_width").is_some_and(|width| {
                    width.trim().eq_ignore_ascii_case(meta.bucket_width.trim())
                })
                && index.options.get("partition_by").is_some_and(|partition| {
                    let groups = partition.split(',').map(str::trim);
                    groups.count() == meta.group_keys.len()
                        && partition
                            .split(',')
                            .zip(&meta.group_keys)
                            .all(|(actual, expected)| is_partitioned_by(actual.trim(), expected))
                })
        })
}

fn bucket_seconds(meta: &RollupMeta) -> Option<i64> {
    let width = meta.bucket_width.trim();
    if width.eq_ignore_ascii_case("1 day") {
        Some(maintenance::DAILY_BUCKET_SECONDS)
    } else {
        width.eq_ignore_ascii_case("1 hour").then_some(3_600)
    }
}

fn supported_aggregates(cassie: &Cassie, meta: &RollupMeta) -> Option<Vec<AggregateSpec>> {
    let schema = cassie.midge.collection_schema(&meta.source_collection)?;
    let stored = meta.aggregates.iter().map(|aggregate| StoredAggregate {
        expression: &aggregate.expression,
        alias: &aggregate.alias,
    });
    let fields = schema.fields.iter().map(|field| AggregateField {
        name: &field.name,
        is_supported_integer: matches!(
            &field.data_type,
            DataType::SmallInt | DataType::Int | DataType::BigInt
        ),
    });
    let aggregates = maintenance::supported_aggregates(stored, &fields)?;
    // The bounded accumulator stores sums in i64, while sum(bigint) is
    // numeric and can exceed i64 even when every source row is in range.
    if aggregates.iter().any(|aggregate| {
        matches!(
            &aggregate.kind,
            AggregateKind::Min(_) | AggregateKind::Max(_)
        ) && bucket_seconds(meta) != Some(maintenance::DAILY_BUCKET_SECONDS)
            || matches!(&aggregate.kind, AggregateKind::Sum(column)
            if schema.fields.iter().any(|field| {
                field.name == *column && field.data_type == DataType::BigInt
            }))
    }) {
        return None;
    }
    Some(aggregates)
}

fn affected_groups(
    report: &RollupSourceChangeReport,
    meta: &RollupMeta,
) -> Option<maintenance::AffectedGroups> {
    let width = bucket_seconds(meta)?;
    let changes = report.rows.iter().map(|row| GroupChange {
        before: row.before.as_ref(),
        after: row.after.as_ref(),
    });
    maintenance::affected_groups(changes, |payload| group_for_payload(payload, meta, width)).ok()
}

fn group_for_payload(
    payload: &serde_json::Map<String, serde_json::Value>,
    meta: &RollupMeta,
    width: i64,
) -> Option<GroupKey> {
    let timestamp = payload.get(&meta.timestamp_field)?.as_str()?;
    let timestamp = parse_timestamp_utc(timestamp).ok()?;
    let value = |field: &String| payload.get(field)?.as_str().map(str::to_owned);
    let (partition, second_partition) = match meta.group_keys.as_slice() {
        [first] => (value(first)?, None),
        [first, second] => (value(first)?, Some(value(second)?)),
        _ => return None,
    };
    Some(GroupKey {
        bucket_seconds: timestamp.unix_timestamp().div_euclid(width) * width,
        partition,
        second_partition,
    })
}

enum RecomputedGroup {
    Ready {
        operation: Option<DocumentWriteOp>,
        snapshot: RollupGroupSnapshot,
    },
    Fallback(&'static str),
}

fn refresh_selected_groups(
    context: RefreshContext<'_>,
    groups: &maintenance::AffectedGroups,
) -> Result<Attempt, QueryError> {
    let controls = context.controls;
    let operation_bytes = groups
        .deltas()
        .len()
        .checked_mul(size_of::<DocumentWriteOp>() + size_of::<RollupGroupSnapshot>())
        .ok_or_else(|| QueryError::General("incremental rollup admission overflow".to_string()))?;
    let mut operation_memory = controls.reserve_query_memory(operation_bytes)?;
    let capacity = groups.deltas().len();
    let mut operations = Vec::new();
    operations
        .try_reserve_exact(capacity)
        .map_err(|error| QueryError::General(error.to_string()))?;
    if operations.capacity() > capacity {
        return Err(QueryError::General(
            "incremental rollup operation allocation exceeded its admission".to_string(),
        ));
    }
    let mut group_snapshots = Vec::new();
    group_snapshots
        .try_reserve_exact(capacity)
        .map_err(|error| QueryError::General(error.to_string()))?;
    if group_snapshots.capacity() > capacity {
        return Err(QueryError::General(
            "incremental rollup group allocation exceeded its admission".to_string(),
        ));
    }
    for (position, (group, count_delta)) in groups.deltas().iter().enumerate() {
        match recompute_group(
            context,
            (position, group),
            *count_delta,
            &mut operation_memory,
        )? {
            RecomputedGroup::Ready {
                operation,
                snapshot,
            } => {
                if let Some(operation) = operation {
                    operations.push(operation);
                }
                group_snapshots.push(snapshot);
            }
            RecomputedGroup::Fallback(reason) => return Ok(Attempt::Fallback(reason)),
        }
        controls.check_interruption().map_err(QueryError::from)?;
    }
    context.cassie.midge.with_transaction_write_gates(
        std::slice::from_ref(&context.meta.output_collection),
        false,
        &controls.storage_request(),
        || publish_selected_groups(context, operations, group_snapshots),
    )
}

/// The fixed inputs shared by every group recomputed in one refresh.
#[derive(Clone, Copy)]
struct RefreshContext<'a> {
    cassie: &'a Cassie,
    meta: &'a RollupMeta,
    index: &'a crate::catalog::IndexMeta,
    source: &'a RollupSourceRead<'a>,
    aggregates: &'a [AggregateSpec],
    changes: Option<&'a GroupChanges>,
    controls: &'a QueryExecutionControls,
}

fn recompute_group(
    context: RefreshContext<'_>,
    (position, group): (usize, &GroupKey),
    count_delta: i64,
    operation_memory: &mut cassie_runtime::controls::QueryMemoryReservation,
) -> Result<RecomputedGroup, QueryError> {
    let RefreshContext {
        meta,
        source,
        aggregates,
        ..
    } = context;
    let id = group_row_id(meta, group)?;
    let stored = source.prior_group(&meta.output_collection, &id)?;
    let Some(prior) = prior_group_count(stored.as_ref(), aggregates) else {
        return Ok(RecomputedGroup::Fallback("rollup-count-missing"));
    };
    let Some(expected_count) = prior.checked_add(count_delta) else {
        return Ok(RecomputedGroup::Fallback("rollup-count-overflow"));
    };
    if expected_count < 0 {
        return Ok(RecomputedGroup::Fallback("rollup-count-underflow"));
    }
    // Without a stored row, a net change of zero does not tell an empty group
    // from one whose row was lost.
    let decided = if expected_count == 0 && stored.is_some() {
        Some(Vec::new())
    } else {
        context.changes.and_then(|changes| {
            changes.aggregates(position, aggregates, stored.as_ref(), expected_count)
        })
    };
    drop(stored);
    let (payload, source_documents_read) = if let Some(outputs) = decided {
        let payload = (expected_count > 0)
            .then(|| group_payload::group_payload(meta, group, outputs))
            .transpose()
            .map_err(QueryError::General)?;
        (payload, 0)
    } else {
        match read_group(context, group, expected_count)? {
            GroupRead::Payload(payload, read) => (payload, read),
            GroupRead::Fallback(reason) => return Ok(RecomputedGroup::Fallback(reason)),
        }
    };
    let operation = if let Some(payload) = payload {
        let id = super::stable_rollup_row_id(meta, &payload)?;
        let payload_bytes = super::rollup_payload::json_value_heap_size(&payload)?;
        let retained_bytes = id.capacity().checked_add(payload_bytes).ok_or_else(|| {
            QueryError::General("incremental rollup admission overflow".to_string())
        })?;
        operation_memory.try_grow(retained_bytes)?;
        Some(DocumentWriteOp::Put { id, payload })
    } else if prior > 0 {
        operation_memory.try_grow(id.capacity())?;
        Some(DocumentWriteOp::Delete { id })
    } else {
        None
    };
    let snapshot = snapshot_group(group, source_documents_read)?;
    let snapshot_bytes = snapshot
        .device
        .capacity()
        .checked_add(snapshot.bucket.capacity())
        .ok_or_else(|| QueryError::General("incremental rollup admission overflow".to_string()))?;
    operation_memory.try_grow(snapshot_bytes)?;
    Ok(RecomputedGroup::Ready {
        operation,
        snapshot,
    })
}

enum GroupRead {
    /// The group, absent when it is empty, and the number of source rows read.
    Payload(Option<serde_json::Value>, usize),
    Fallback(&'static str),
}

/// Reads a group that its changes do not decide from its source rows.
fn read_group(
    context: RefreshContext<'_>,
    group: &GroupKey,
    expected_count: i64,
) -> Result<GroupRead, QueryError> {
    let RefreshContext {
        meta,
        index,
        source,
        aggregates,
        controls,
        ..
    } = context;
    let mut scan = match scan_selected_group(source, index, meta, group, controls)? {
        ControlledTimeSeriesDocumentScanOutcome::Native(report) => report,
        ControlledTimeSeriesDocumentScanOutcome::Fallback(reason) => {
            return Ok(GroupRead::Fallback(reason));
        }
    };
    let source_documents_read = scan.documents.len();
    scan.documents.retain(|document| {
        meta.group_keys
            .iter()
            .zip(group.values())
            .all(|(key, value)| {
                document
                    .payload
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    == Some(value)
            })
    });
    let observed_count = i64::try_from(scan.documents.len())
        .map_err(|_| QueryError::General("rollup count exceeds int8".to_string()))?;
    if observed_count != expected_count {
        return Ok(GroupRead::Fallback("rollup-count-mismatch"));
    }
    let payload = (observed_count > 0)
        .then(|| aggregate_group_payload(meta, group, &scan.documents, aggregates))
        .transpose()?;
    Ok(GroupRead::Payload(payload, source_documents_read))
}

fn publish_selected_groups(
    context: RefreshContext<'_>,
    operations: Vec<DocumentWriteOp>,
    group_snapshots: Vec<RollupGroupSnapshot>,
) -> Result<Attempt, QueryError> {
    let RefreshContext {
        cassie,
        meta,
        source,
        index,
        ..
    } = context;
    let mut updated = cassie
        .catalog
        .get_rollup(&meta.name)
        .ok_or_else(|| QueryError::General(format!("rollup '{}' disappeared", meta.name)))?;
    if updated != *meta {
        return Ok(Attempt::Fallback("rollup-cursor-changed"));
    }
    updated.state = RollupState::Ready;
    updated.output_key_format = RollupMeta::CURRENT_OUTPUT_KEY_FORMAT;
    updated.refresh_cursor.last_refresh_ms = super::now_ms();
    updated.refresh_cursor.source_generation = source.generation();
    updated.refresh_cursor.source_epoch = cassie.runtime.data_epoch();
    updated.refresh_cursor.source_row_count = cassie
        .catalog
        .get_cardinality_stats(&meta.source_collection)
        .map_or(0, |stats| stats.row_count);
    updated.refresh_cursor.lag_rows = 0;
    let mut options = cassie_storage::adapter::DocumentWriteBatchOptions::buffered(
        cassie.midge.write_options_buffered(),
    );
    source.stage_publication(&mut options, &updated, None, Some(index))?;
    if cassie.rollups_for_source(&meta.source_collection).len() == 1 {
        source.stage_debt_retirement(&mut options)?;
    }
    let report = cassie
        .midge
        .apply_document_write_batch_with_options(&meta.output_collection, operations, &options)
        .map_err(QueryError::from)?;
    cassie.catalog.register_rollup(updated);
    cassie.catalog.adjust_committed_row_cardinality(
        &meta.output_collection,
        report.collection_generation,
        report.row_delta,
    );
    cassie.runtime.record_rollup_refresh(meta.name.clone());
    Ok(Attempt::Refreshed(group_snapshots))
}

/// The rows that the stored group counts, zero when there is no such group.
fn prior_group_count(
    stored: Option<&serde_json::Value>,
    aggregates: &[AggregateSpec],
) -> Option<i64> {
    let alias = aggregates.iter().find_map(|aggregate| {
        matches!(&aggregate.kind, AggregateKind::Count).then_some(&aggregate.alias)
    })?;
    stored.map_or(Some(0), |row| {
        row.get(alias).and_then(serde_json::Value::as_i64)
    })
}

fn group_row_id(meta: &RollupMeta, group: &GroupKey) -> Result<String, QueryError> {
    cassie_maintenance::rollups::row_identity::stable_group_values_row_id(
        meta,
        group.bucket_seconds,
        group.values(),
    )
    .map_err(QueryError::General)
}

fn physical_partition(group: &GroupKey) -> Cow<'_, str> {
    group.second_partition.as_ref().map_or_else(
        || Cow::Borrowed(group.partition.as_str()),
        |second| Cow::Owned(format!("{}\u{1f}{second}", group.partition)),
    )
}

fn scan_selected_group(
    source: &RollupSourceRead<'_>,
    index: &crate::catalog::IndexMeta,
    meta: &RollupMeta,
    group: &GroupKey,
    controls: &QueryExecutionControls,
) -> Result<ControlledTimeSeriesDocumentScanOutcome, QueryError> {
    let upper = group
        .bucket_seconds
        .checked_add(bucket_seconds(meta).expect("matched fixed UTC bucket"))
        .ok_or_else(|| QueryError::General("rollup bucket upper bound overflow".to_string()))?;
    let partition_bytes = group.second_partition.as_ref().map_or(0, |second| {
        group
            .partition
            .len()
            .saturating_add(second.len())
            .saturating_add(1)
    });
    let _partition_memory = controls.reserve_query_memory(partition_bytes)?;
    let partition = physical_partition(group);
    let mut fields = BTreeSet::from([meta.timestamp_field.clone()]);
    fields.extend(meta.group_keys.iter().cloned());
    for aggregate in &meta.aggregates {
        let Expr::Function(function) = crate::sql::parser::parse_expression(&aggregate.expression)
            .map_err(|error| QueryError::General(error.to_string()))?
        else {
            return Ok(ControlledTimeSeriesDocumentScanOutcome::Fallback(
                "unsupported-rollup-definition",
            ));
        };
        if let Some(Expr::Column(field)) = function.args.first() {
            if field != "*" {
                fields.insert(field.clone());
            }
        }
    }
    let fields = fields.into_iter().collect::<Vec<_>>();
    source
        .scan_bucket(
            index,
            &partition,
            group.bucket_seconds,
            upper,
            &fields,
            &controls.storage_request(),
        )
        .map_err(QueryError::from)
}

fn aggregate_group_payload(
    meta: &RollupMeta,
    group: &GroupKey,
    documents: &[DocumentRef],
    aggregates: &[AggregateSpec],
) -> Result<serde_json::Value, QueryError> {
    group_payload::aggregate_group_payload(
        meta,
        group,
        documents,
        |document| &document.payload,
        aggregates,
    )
    .map_err(QueryError::General)
}

fn snapshot_group(
    group: &GroupKey,
    source_documents_read: usize,
) -> Result<RollupGroupSnapshot, QueryError> {
    let bucket = time::OffsetDateTime::from_unix_timestamp(group.bucket_seconds)
        .map_err(|error| QueryError::General(error.to_string()))?
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|error| QueryError::General(error.to_string()))?;
    Ok(RollupGroupSnapshot {
        device: physical_partition(group).into_owned(),
        bucket,
        source_documents_read,
    })
}

#[cfg(test)]
#[path = "incremental/tests.rs"]
mod tests;
