//! Finds the expired rows of a scheduled run through a time-series index.

use super::super::super::time_series_read::index_error_reason;
use super::{
    account_retention_row, increment, Cassie, QueryError, QueryExecutionControls,
    QueryStorageRequest, RetentionPolicyMeta, StagedRetentionRows, BATCH_ROWS,
};
use crate::catalog::{IndexKind, IndexMeta};
use crate::types::extended::ExtendedType;
use crate::types::DataType;
use cassie_storage::adapter::time_series_indexes::OldestTimeSeriesEntriesOutcome;

/// The next batch of the window, or `None` when the row scan has to find it.
///
/// A batch deletes its rows from the index too, so the next one starts at the
/// oldest entry again and needs no cursor. A window with a cursor belongs to
/// the row scan, which reads in another order.
pub(super) fn stage_rows(
    cassie: &Cassie,
    metadata: &RetentionPolicyMeta,
    delete_before: time::OffsetDateTime,
    controls: &QueryExecutionControls,
) -> Result<Option<StagedRetentionRows>, QueryError> {
    if metadata.pending_last_row_id.is_some() {
        return Ok(None);
    }
    let Some(index) = time_column_index(cassie, metadata) else {
        return Ok(None);
    };
    let before = (delete_before.unix_timestamp(), delete_before.nanosecond());
    let reason = match cassie
        .midge
        .oldest_time_series_entries(&index, before, BATCH_ROWS + 1, &controls.storage_request())
        .map_err(cassie_runtime::CassieError::from)
    {
        Ok(OldestTimeSeriesEntriesOutcome::Native(entries)) => {
            return stage_entries(cassie, metadata, &entries.ids, delete_before, controls);
        }
        Ok(OldestTimeSeriesEntriesOutcome::Fallback(reason)) => reason,
        Err(cassie_runtime::CassieError::ResourceLimit(_)) => return Ok(None),
        Err(error) => index_error_reason(error)?,
    };
    cassie.runtime.record_time_series_fallback(reason);
    Ok(None)
}

fn stage_entries(
    cassie: &Cassie,
    metadata: &RetentionPolicyMeta,
    ids: &[String],
    delete_before: time::OffsetDateTime,
    controls: &QueryExecutionControls,
) -> Result<Option<StagedRetentionRows>, QueryError> {
    let mut staged = StagedRetentionRows::new(cassie, None)?;
    staged.has_more = ids.len() > BATCH_ROWS;
    for id in ids.iter().take(BATCH_ROWS) {
        controls.check_interruption().map_err(QueryError::from)?;
        let Some(document) = cassie
            .midge
            .get_document(&metadata.collection, id)
            .map_err(QueryError::from)?
        else {
            cassie
                .runtime
                .record_time_series_fallback("dangling-bucket-membership");
            return Ok(None);
        };
        staged.scanned = increment(staged.scanned)?;
        account_retention_row(
            cassie,
            &mut staged,
            metadata,
            &document,
            delete_before,
            controls,
        )?;
    }
    if staged.has_more {
        // Rows that a foreign key keeps stay in front of the next batch. When
        // they fill most of this one, the row scan passes them by its cursor.
        if staged.deleted < BATCH_ROWS as u64 / 2 {
            return Ok(None);
        }
        // The batch that ends the window counts them.
        staged.skipped = 0;
    }
    Ok(Some(staged))
}

fn time_column_index(cassie: &Cassie, metadata: &RetentionPolicyMeta) -> Option<IndexMeta> {
    // The index holds every value of these types, the infinite ones included.
    let schema = cassie.midge.collection_schema(&metadata.collection)?;
    schema.fields.iter().find(|field| {
        field.name.eq_ignore_ascii_case(&metadata.timestamp_field)
            && matches!(
                field.data_type,
                DataType::Timestamp | DataType::Extended(ExtendedType::TimestampTz { .. })
            )
    })?;
    cassie
        .catalog
        .list_indexes(&metadata.collection)
        .into_iter()
        .find(|index| {
            index.kind == IndexKind::TimeSeries
                && index.field.eq_ignore_ascii_case(&metadata.timestamp_field)
        })
}
