//! Generation-fenced publication of complete rollup output.

use std::collections::HashMap;

use cassie_runtime::controls::QueryExecutionControls;
use cassie_storage::adapter::time_series_indexes::RollupSourceRead;
use cassie_storage::adapter::{DocumentWriteBatchOptions, DocumentWriteOp, QueryStorageRequest};

#[cfg(any(test, feature = "transport-test-hooks"))]
use crate::executor::{observe_rollup_publication, RollupPublicationCheckpoint};

use super::{
    aggregate_data_type, create_rollup_collection, ensure_current_rollup_format, matching, now_ms,
    rollup_payload, rollup_schema, same_rollup_definition, Cassie, FunctionMeta, QueryError,
    RollupMeta, RollupState,
};

pub(super) fn ensure_source_generation(
    cassie: &Cassie,
    meta: &RollupMeta,
    source: &RollupSourceRead<'_>,
) -> Result<(), QueryError> {
    let current_generation = cassie
        .midge
        .committed_collection_generation(&meta.source_collection)
        .map_err(QueryError::from)?;
    let current_identity = cassie
        .midge
        .current_row_schema_identity(&meta.source_collection)?;
    if current_generation != source.generation() || current_identity != Some(source.relation_id()) {
        return Err(QueryError::General(
            "source changed while rollup output was being prepared; retry refresh".to_string(),
        ));
    }
    Ok(())
}

pub(super) fn publish_rollup_rows(
    cassie: &Cassie,
    meta: RollupMeta,
    rows: rollup_payload::OwnedRollupRows,
    source: &RollupSourceRead<'_>,
    refresh_functions: Option<&HashMap<String, FunctionMeta>>,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    let output_collection = meta.output_collection.clone();
    #[cfg(any(test, feature = "transport-test-hooks"))]
    observe_rollup_publication(RollupPublicationCheckpoint::OutputGate, source.generation());
    // Gate only the output. Source writes must keep committing while a
    // publication is in flight; the generation checks mark it stale instead.
    cassie.midge.with_transaction_write_gates(
        std::slice::from_ref(&output_collection),
        false,
        &controls.storage_request(),
        || publish_rollup_rows_gated(cassie, meta, rows, source, refresh_functions, controls),
    )
}

fn publish_rollup_rows_gated(
    cassie: &Cassie,
    mut meta: RollupMeta,
    rows: rollup_payload::OwnedRollupRows,
    source: &RollupSourceRead<'_>,
    refresh_functions: Option<&HashMap<String, FunctionMeta>>,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    ensure_current_rollup_format(&meta)?;
    let current_meta = cassie
        .catalog
        .get_rollup(&meta.name)
        .ok_or_else(|| QueryError::General(format!("rollup '{}' does not exist", meta.name)))?;
    if !same_rollup_definition(&meta, &current_meta) {
        return Err(QueryError::General(format!(
            "rollup '{}' definition changed before publication; retry refresh",
            meta.name
        )));
    }
    ensure_source_generation(cassie, &meta, source)?;
    // Compare the stored definition before changing its derived types. An
    // ALTER COLUMN can change the aggregate result without changing its SQL.
    // CREATE has already published its fenced Building definition.
    if let Some(user_functions) = refresh_functions {
        let schema = cassie
            .midge
            .collection_schema(&meta.source_collection)
            .ok_or_else(|| QueryError::General("missing rollup source schema".into()))?;
        for aggregate in &mut meta.aggregates {
            let function = matching::stored_aggregate(aggregate)
                .ok_or_else(|| QueryError::General("invalid rollup aggregate".into()))?;
            aggregate.data_type = aggregate_data_type(&schema, &function, user_functions);
        }
        meta.state = RollupState::Building;
        controls.check_interruption()?;
        source.publish_building(&meta)?;
        cassie.catalog.register_rollup(meta.clone());
    }

    let building = meta.clone();
    let source_generation = source.generation();
    #[cfg(any(test, feature = "transport-test-hooks"))]
    observe_rollup_publication(
        RollupPublicationCheckpoint::ReplaceOutput,
        source_generation,
    );
    controls.check_interruption()?;
    create_rollup_collection(cassie, &meta)?;
    #[cfg(any(test, feature = "transport-test-hooks"))]
    observe_rollup_publication(
        RollupPublicationCheckpoint::ReadyMetadata,
        source_generation,
    );
    let generation_after_publication = cassie
        .midge
        .committed_collection_generation(&meta.source_collection)
        .map_err(QueryError::from)?;
    meta.state = if generation_after_publication == source_generation {
        RollupState::Ready
    } else {
        RollupState::Stale
    };
    meta.output_key_format = RollupMeta::CURRENT_OUTPUT_KEY_FORMAT;
    meta.refresh_cursor.last_refresh_ms = now_ms();
    meta.refresh_cursor.source_generation = source_generation;
    meta.refresh_cursor.source_epoch = cassie.runtime.data_epoch();
    meta.refresh_cursor.source_row_count = cassie
        .catalog
        .get_cardinality_stats(&meta.source_collection)
        .map_or(0, |stats| stats.row_count);
    meta.refresh_cursor.lag_rows = if generation_after_publication == source_generation {
        0
    } else {
        meta.refresh_cursor.lag_rows.saturating_add(1)
    };
    if generation_after_publication != source_generation {
        cassie
            .midge
            .put_rollup(&meta)
            .map_err(|error| QueryError::General(error.to_string()))?;
        cassie.catalog.register_rollup(meta.clone());
        return Err(QueryError::General(
            "source changed while rollup output was being published; retry refresh".to_string(),
        ));
    }
    replace_rollup_rows(cassie, &meta, &building, source, rows, controls)?;
    cassie.catalog.register_rollup(meta.clone());
    cassie.runtime.record_rollup_refresh(meta.name);
    Ok(())
}

fn replace_rollup_rows(
    cassie: &Cassie,
    meta: &RollupMeta,
    building: &RollupMeta,
    source: &RollupSourceRead<'_>,
    mut rows: rollup_payload::OwnedRollupRows,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    let operation_bytes = rows
        .len()
        .checked_mul(std::mem::size_of::<DocumentWriteOp>())
        .ok_or_else(|| QueryError::General("rollup write admission overflow".to_string()))?;
    let mut operation_memory = controls.reserve_query_memory(operation_bytes)?;
    let mut operations = Vec::new();
    operations
        .try_reserve_exact(rows.len())
        .map_err(|error| QueryError::General(error.to_string()))?;
    if operations.capacity() > rows.len() {
        return Err(QueryError::General(
            "rollup write allocation exceeded its admission".to_string(),
        ));
    }
    let schema = rollup_schema(cassie, meta);
    rows.publish_with(|_index, payload| {
        let id = rollup_payload::output_row_id(meta, &schema, &payload)?;
        let payload_bytes = rollup_payload::json_value_heap_size(&payload)?;
        let retained_bytes = id
            .capacity()
            .checked_add(payload_bytes)
            .ok_or_else(|| QueryError::General("rollup write admission overflow".to_string()))?;
        operation_memory.try_grow(retained_bytes)?;
        operations.push(DocumentWriteOp::Put { id, payload });
        super::check_timeout(controls)?;
        Ok(())
    })?;
    let mut options = DocumentWriteBatchOptions::buffered(cassie.midge.write_options_buffered());
    source.stage_publication(&mut options, meta, Some(building), None)?;
    cassie
        .midge
        .apply_document_write_batch_with_options(&meta.output_collection, operations, &options)
        .map_err(QueryError::from)?;
    cassie
        .refresh_cardinality_stats(&meta.output_collection)
        .map_err(|error| QueryError::General(error.to_string()))?;
    Ok(())
}
