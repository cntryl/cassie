use std::collections::BTreeSet;
use std::mem::size_of;

use crate::catalog::{IndexKind, RollupMeta, RollupState};
use crate::runtime::RollupGroupSnapshot;
use crate::sql::ast::Expr;
use crate::types::{temporal::parse_timestamp_utc, DataType};
#[cfg(test)]
use cassie_maintenance::rollups::incremental::MAX_AFFECTED_GROUPS;
use cassie_maintenance::rollups::incremental::{
    self as maintenance, AggregateAccumulator, AggregateField, AggregateInput, AggregateKind,
    AggregateSpec, FallbackReason, GroupChange, GroupKey, RefreshCheck, StoredAggregate,
};
use cassie_storage::adapter::documents::RollupSourceChangeReport;
use cassie_storage::adapter::time_series_indexes::{
    ControlledTimeSeriesDocumentScanOutcome, ControlledTimeSeriesIndexScanOutcome,
};
use cassie_storage::adapter::{DocumentRef, DocumentWriteOp};

use super::{Cassie, QueryError, QueryExecutionControls};

enum Attempt {
    Refreshed(Vec<RollupGroupSnapshot>),
    Fallback(&'static str),
}

enum SelectedGroupScan {
    Documents(
        Vec<DocumentRef>,
        Vec<cassie_core::request::RequestMemoryReservation>,
    ),
    Fallback(&'static str),
}

pub(super) fn try_refresh_rollup(
    cassie: &Cassie,
    meta: &RollupMeta,
    report: &RollupSourceChangeReport,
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
    let attempt = try_refresh_rollup_inner(cassie, meta, report, controls)?;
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
    let current_generation = cassie
        .midge
        .collection_generation(&meta.source_collection)
        .map_err(QueryError::from)?;
    if let Some(reason) = maintenance::fallback_reason(RefreshCheck::SourceGeneration {
        cursor_generation: meta.refresh_cursor.source_generation,
        current_generation,
    }) {
        return Ok(Attempt::Fallback(reason.as_str()));
    }
    let Some(index) = matching_index(cassie, meta) else {
        let reason = maintenance::fallback_reason(RefreshCheck::MatchingIndex { available: false })
            .expect("unavailable matching index has a fallback reason");
        return Ok(Attempt::Fallback(reason.as_str()));
    };
    let Some(aggregates) = supported_aggregates(cassie, meta) else {
        let reason =
            maintenance::fallback_reason(RefreshCheck::SupportedAggregates { supported: false })
                .expect("unsupported aggregate has a fallback reason");
        return Ok(Attempt::Fallback(reason.as_str()));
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
    let output_collection = meta.output_collection.clone();
    let source_collection = meta.source_collection.clone();
    let collections = [source_collection, output_collection];
    cassie.midge.with_collection_gates(&collections, || {
        refresh_selected_groups(
            cassie,
            meta,
            &index,
            &groups,
            &aggregates,
            current_generation,
            controls,
        )
    })
}

fn matching_index(cassie: &Cassie, meta: &RollupMeta) -> Option<crate::catalog::IndexMeta> {
    if !meta.bucket_width.trim().eq_ignore_ascii_case("1 day")
        || meta.origin.is_some()
        || meta.filter_expr.is_some()
        || meta.group_keys.len() != 1
    {
        return None;
    }
    let group_key = &meta.group_keys[0];
    let schema = cassie.midge.collection_schema(&meta.source_collection)?;
    let timestamp = schema
        .fields
        .iter()
        .find(|field| field.name.eq_ignore_ascii_case(&meta.timestamp_field))?;
    let partition = schema
        .fields
        .iter()
        .find(|field| field.name.eq_ignore_ascii_case(group_key))?;
    // NOT NULL is a catalog constraint; the stored field schema stays nullable.
    let not_null = cassie.catalog.not_null_fields(&meta.source_collection);
    let is_not_null = |name: &str| {
        not_null
            .iter()
            .any(|field| field.eq_ignore_ascii_case(name))
    };
    if !is_not_null(&timestamp.name)
        || !matches!(
            &timestamp.data_type,
            DataType::Timestamp
                | DataType::Extended(crate::types::extended::ExtendedType::TimestampTz { .. })
        )
        || !is_not_null(&partition.name)
        || !matches!(&partition.data_type, DataType::Text)
    {
        return None;
    }
    cassie
        .catalog
        .list_indexes(&meta.source_collection)
        .into_iter()
        .find(|index| {
            index.kind == IndexKind::TimeSeries
                && index.field.eq_ignore_ascii_case(&meta.timestamp_field)
                && index
                    .options
                    .get("bucket_width")
                    .is_some_and(|width| width.trim().eq_ignore_ascii_case("1 day"))
                && index
                    .options
                    .get("partition_by")
                    .is_some_and(|partition| partition.trim().eq_ignore_ascii_case(group_key))
        })
}

fn supported_aggregates(cassie: &Cassie, meta: &RollupMeta) -> Option<Vec<AggregateSpec>> {
    let schema = cassie.midge.collection_schema(&meta.source_collection)?;
    let stored = meta
        .aggregates
        .iter()
        .map(|aggregate| StoredAggregate {
            expression: &aggregate.expression,
            alias: &aggregate.alias,
        })
        .collect::<Vec<_>>();
    let fields = schema.fields.iter().map(|field| AggregateField {
        name: &field.name,
        is_supported_integer: matches!(
            &field.data_type,
            DataType::SmallInt | DataType::Int | DataType::BigInt
        ),
    });
    maintenance::supported_aggregates(&stored, fields)
}

fn affected_groups(
    report: &RollupSourceChangeReport,
    meta: &RollupMeta,
) -> Option<maintenance::AffectedGroups> {
    collect_affected_groups(report, meta).ok()
}

fn collect_affected_groups(
    report: &RollupSourceChangeReport,
    meta: &RollupMeta,
) -> Result<maintenance::AffectedGroups, maintenance::AffectedGroupError> {
    let group_key = &meta.group_keys[0];
    maintenance::affected_groups(report.rows.iter().map(|row| {
        let before = match row.before.as_ref() {
            Some(payload) => match group_for_payload(payload, &meta.timestamp_field, group_key) {
                Some(group) => Some(group),
                None => return GroupChange::Invalid,
            },
            None => None,
        };
        let after = match row.after.as_ref() {
            Some(payload) => match group_for_payload(payload, &meta.timestamp_field, group_key) {
                Some(group) => Some(group),
                None => return GroupChange::Invalid,
            },
            None => None,
        };
        GroupChange::Changed { before, after }
    }))
}

fn group_for_payload(
    payload: &serde_json::Map<String, serde_json::Value>,
    timestamp_field: &str,
    group_key: &str,
) -> Option<GroupKey> {
    let timestamp = payload.get(timestamp_field)?.as_str()?;
    let partition = payload.get(group_key)?.as_str()?;
    let timestamp = parse_timestamp_utc(timestamp).ok()?;
    Some(maintenance::group_key(
        timestamp.unix_timestamp(),
        partition.to_owned(),
    ))
}

enum RecomputedGroup {
    Ready {
        operation: Option<DocumentWriteOp>,
        snapshot: RollupGroupSnapshot,
    },
    Fallback(&'static str),
}

fn refresh_selected_groups(
    cassie: &Cassie,
    meta: &RollupMeta,
    index: &crate::catalog::IndexMeta,
    groups: &maintenance::AffectedGroups,
    aggregates: &[AggregateSpec],
    source_generation: u64,
    controls: &QueryExecutionControls,
) -> Result<Attempt, QueryError> {
    if cassie
        .midge
        .collection_generation(&meta.source_collection)
        .map_err(QueryError::from)?
        != source_generation
    {
        return Ok(Attempt::Fallback("source-generation-changed"));
    }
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
    let context = RefreshContext {
        cassie,
        meta,
        index,
        aggregates,
        controls,
    };
    for (group, count_delta) in groups.deltas() {
        match recompute_group(context, group, *count_delta, &mut operation_memory)? {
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
    publish_selected_groups(cassie, meta, operations, group_snapshots, source_generation)
}

/// The fixed inputs shared by every group recomputed in one refresh.
#[derive(Clone, Copy)]
struct RefreshContext<'a> {
    cassie: &'a Cassie,
    meta: &'a RollupMeta,
    index: &'a crate::catalog::IndexMeta,
    aggregates: &'a [AggregateSpec],
    controls: &'a QueryExecutionControls,
}

fn recompute_group(
    context: RefreshContext<'_>,
    group: &GroupKey,
    count_delta: i64,
    operation_memory: &mut crate::runtime::QueryMemoryReservation,
) -> Result<RecomputedGroup, QueryError> {
    let RefreshContext {
        cassie,
        meta,
        index,
        aggregates,
        controls,
    } = context;
    let Some(prior) = prior_group_count(cassie, meta, group, aggregates)? else {
        return Ok(RecomputedGroup::Fallback("rollup-count-missing"));
    };
    let Some(expected_count) = prior.checked_add(count_delta) else {
        return Ok(RecomputedGroup::Fallback("rollup-count-overflow"));
    };
    if expected_count < 0 {
        return Ok(RecomputedGroup::Fallback("rollup-count-underflow"));
    }
    let (documents, _scan_memory) = match scan_selected_group(cassie, index, meta, group, controls)?
    {
        SelectedGroupScan::Documents(documents, memory) => (documents, memory),
        SelectedGroupScan::Fallback(reason) => return Ok(RecomputedGroup::Fallback(reason)),
    };
    let observed_count = i64::try_from(documents.len())
        .map_err(|_| QueryError::General("rollup count exceeds int8".to_string()))?;
    if observed_count != expected_count {
        return Ok(RecomputedGroup::Fallback("rollup-count-mismatch"));
    }
    let operation = if documents.is_empty() {
        if prior > 0 {
            let id = super::stable_group_row_id(meta, group.bucket_seconds, &group.partition)?;
            operation_memory.try_grow(id.capacity())?;
            Some(DocumentWriteOp::Delete { id })
        } else {
            None
        }
    } else {
        let payload = aggregate_group_payload(meta, group, &documents, aggregates)?;
        let id = super::stable_rollup_row_id(meta, &payload)?;
        let payload_bytes = super::rollup_payload::json_value_heap_size(&payload)?;
        let retained_bytes = id.capacity().checked_add(payload_bytes).ok_or_else(|| {
            QueryError::General("incremental rollup admission overflow".to_string())
        })?;
        operation_memory.try_grow(retained_bytes)?;
        Some(DocumentWriteOp::Put { id, payload })
    };
    let snapshot = snapshot_group(group)?;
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

fn publish_selected_groups(
    cassie: &Cassie,
    meta: &RollupMeta,
    operations: Vec<DocumentWriteOp>,
    group_snapshots: Vec<RollupGroupSnapshot>,
    source_generation: u64,
) -> Result<Attempt, QueryError> {
    let generation = cassie
        .midge
        .collection_generation(&meta.source_collection)
        .map_err(QueryError::from)?;
    if generation != source_generation {
        return Ok(Attempt::Fallback("source-generation-changed"));
    }
    let mut updated = cassie
        .catalog
        .get_rollup(&meta.name)
        .ok_or_else(|| QueryError::General(format!("rollup '{}' disappeared", meta.name)))?;
    if updated.refresh_cursor.source_generation != meta.refresh_cursor.source_generation
        || updated.state != RollupState::Ready
    {
        return Ok(Attempt::Fallback("rollup-cursor-changed"));
    }
    updated.state = RollupState::Ready;
    updated.output_key_format = RollupMeta::CURRENT_OUTPUT_KEY_FORMAT;
    updated.refresh_cursor.last_refresh_ms = super::now_ms();
    updated.refresh_cursor.source_generation = source_generation;
    updated.refresh_cursor.source_epoch = cassie.runtime.data_epoch();
    updated.refresh_cursor.source_row_count = cassie
        .catalog
        .get_cardinality_stats(&meta.source_collection)
        .map_or(0, |stats| stats.row_count);
    updated.refresh_cursor.lag_rows = 0;
    let (database, key, value) = cassie
        .midge
        .rollup_data_write(&updated)
        .map_err(QueryError::from)?;
    let mut options = cassie_storage::adapter::DocumentWriteBatchOptions::buffered(
        cassie.midge.write_options_buffered(),
    );
    options.data_database = Some(database);
    options.additional_data_writes.push((key, Some(value)));
    cassie
        .midge
        .apply_document_write_batch_with_options(&meta.output_collection, operations, &options)
        .map_err(QueryError::from)?;
    cassie.catalog.register_rollup(updated);
    cassie
        .refresh_cardinality_stats(&meta.output_collection)
        .map_err(QueryError::from)?;
    cassie.runtime.record_rollup_refresh(meta.name.clone());
    Ok(Attempt::Refreshed(group_snapshots))
}

fn prior_group_count(
    cassie: &Cassie,
    meta: &RollupMeta,
    group: &GroupKey,
    aggregates: &[AggregateSpec],
) -> Result<Option<i64>, QueryError> {
    let id = super::stable_group_row_id(meta, group.bucket_seconds, &group.partition)?;
    let Some(document) = cassie
        .midge
        .get_document(&meta.output_collection, &id)
        .map_err(QueryError::from)?
    else {
        return Ok(Some(0));
    };
    let Some(alias) = aggregates.iter().find_map(|aggregate| {
        matches!(&aggregate.kind, AggregateKind::Count).then_some(&aggregate.alias)
    }) else {
        return Ok(None);
    };
    Ok(document
        .payload
        .get(alias)
        .and_then(serde_json::Value::as_i64))
}

fn scan_selected_group(
    cassie: &Cassie,
    index: &crate::catalog::IndexMeta,
    meta: &RollupMeta,
    group: &GroupKey,
    controls: &QueryExecutionControls,
) -> Result<SelectedGroupScan, QueryError> {
    let upper = group
        .bucket_seconds
        .checked_add(DAILY_BUCKET_SECONDS)
        .ok_or_else(|| QueryError::General("rollup bucket upper bound overflow".to_string()))?;
    let (hits, scan_memory) = match cassie
        .midge
        .scan_time_series_index_controlled(
            index,
            Some(&group.partition),
            Some(group.bucket_seconds),
            Some(upper),
            &controls.storage_request(),
        )
        .map_err(QueryError::from)?
    {
        ControlledTimeSeriesIndexScanOutcome::Native(report) => (report.hits, report.memory),
        ControlledTimeSeriesIndexScanOutcome::Fallback(reason) => {
            return Ok(SelectedGroupScan::Fallback(reason));
        }
    };
    let mut fields = BTreeSet::from([meta.timestamp_field.clone(), meta.group_keys[0].clone()]);
    for aggregate in &meta.aggregates {
        let Expr::Function(function) = crate::sql::parser::parse_expression(&aggregate.expression)
            .map_err(|error| QueryError::General(error.to_string()))?
        else {
            return Ok(SelectedGroupScan::Fallback("unsupported-rollup-definition"));
        };
        if let Some(Expr::Column(field)) = function.args.first() {
            if field != "*" {
                fields.insert(field.clone());
            }
        }
    }
    let fields = fields.into_iter().collect::<Vec<_>>();
    match cassie
        .midge
        .scan_time_series_hit_documents_controlled(
            index,
            &hits,
            &fields,
            &controls.storage_request(),
        )
        .map_err(QueryError::from)?
    {
        ControlledTimeSeriesDocumentScanOutcome::Native(report) => {
            let mut memory = scan_memory;
            memory.push(report.memory);
            Ok(SelectedGroupScan::Documents(report.documents, memory))
        }
        ControlledTimeSeriesDocumentScanOutcome::Fallback(reason) => {
            Ok(SelectedGroupScan::Fallback(reason))
        }
    }
}

fn aggregate_group_payload(
    meta: &RollupMeta,
    group: &GroupKey,
    documents: &[DocumentRef],
    aggregates: &[AggregateSpec],
) -> Result<serde_json::Value, QueryError> {
    let bucket = time::OffsetDateTime::from_unix_timestamp(group.bucket_seconds)
        .map_err(|error| QueryError::General(error.to_string()))?
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|error| QueryError::General(error.to_string()))?;
    let mut payload = serde_json::Map::new();
    payload.insert(meta.bucket_expr.clone(), serde_json::Value::String(bucket));
    payload.insert(
        meta.group_keys[0].clone(),
        serde_json::Value::String(group.partition.clone()),
    );
    let count = i64::try_from(documents.len())
        .map_err(|_| QueryError::General("rollup count exceeds int8".to_string()))?;
    let mut values = AggregateAccumulator::new(aggregates, count);
    for (index, aggregate) in aggregates.iter().enumerate() {
        let field = match &aggregate.kind {
            AggregateKind::Count => continue,
            AggregateKind::Sum(field) | AggregateKind::Min(field) | AggregateKind::Max(field) => {
                field
            }
        };
        for document in documents {
            let input = match document.payload.get(field) {
                None | Some(serde_json::Value::Null) => AggregateInput::Null,
                Some(raw) => raw
                    .as_i64()
                    .map_or(AggregateInput::NonInteger, AggregateInput::Integer),
            };
            values.observe(index, input).map_err(|error| match error {
                maintenance::AggregateError::NonIntegerSource => QueryError::General(format!(
                    "incremental rollup source field '{field}' is not an integer"
                )),
                maintenance::AggregateError::SumOverflow => {
                    QueryError::General("rollup SUM overflow".to_string())
                }
                maintenance::AggregateError::InvalidAggregateIndex
                | maintenance::AggregateError::CountValueObserved => QueryError::General(
                    "incremental rollup aggregate input does not match its definition".to_owned(),
                ),
            })?;
        }
    }
    for aggregate in values.finish() {
        payload.insert(
            aggregate.alias,
            aggregate.value.map_or(serde_json::Value::Null, |number| {
                serde_json::Value::Number(number.into())
            }),
        );
    }
    Ok(serde_json::Value::Object(payload))
}

fn snapshot_group(group: &GroupKey) -> Result<RollupGroupSnapshot, QueryError> {
    let bucket = time::OffsetDateTime::from_unix_timestamp(group.bucket_seconds)
        .map_err(|error| QueryError::General(error.to_string()))?
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|error| QueryError::General(error.to_string()))?;
    Ok(RollupGroupSnapshot {
        device: group.partition.clone(),
        bucket,
    })
}

#[cfg(test)]
#[path = "incremental/tests.rs"]
mod tests;
