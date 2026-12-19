use super::super::{Cassie, QueryError, QueryExecutionControls};
use super::ownership::RetentionOwner;
use crate::catalog::{RetentionPolicyMeta, RetentionScheduleState};
use cassie_runtime::QueryResult;
use cassie_storage::adapter::{OrderedRowBound, OrderedRowScanRequest, RowDecode};

const BATCH_ROWS: usize = 256;
const MICROS_PER_DAY: i64 = 86_400_000_000;

pub(super) fn enforce_due(
    cassie: &Cassie,
    owner: &RetentionOwner,
    mut metadata: RetentionPolicyMeta,
    due_at: &str,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let tick = super::parse_timestamp(due_at)?;
    let due = prepare_due_window(&mut metadata, tick);
    enforce_window(cassie, owner, metadata, due, controls)
}

fn prepare_due_window(
    metadata: &mut RetentionPolicyMeta,
    tick: time::OffsetDateTime,
) -> Result<bool, QueryError> {
    match metadata.schedule_state {
        RetentionScheduleState::Unscheduled => {
            return Err(QueryError::General(format!(
                "retention policy '{}' has no schedule",
                metadata.name
            )));
        }
        RetentionScheduleState::Suspended => return Ok(false),
        RetentionScheduleState::Active => {}
    }
    if metadata.pending_cutoff_us.is_some() {
        return Ok(true);
    }
    let Some(next_due_at_us) = metadata.next_due_at_us else {
        return Err(QueryError::General(format!(
            "retention policy '{}' is missing its next due time",
            metadata.name
        )));
    };
    if tick < super::timestamp_from_micros(next_due_at_us)? {
        return Ok(false);
    }
    metadata.pending_cutoff_us = Some(super::timestamp_micros(tick)?);
    metadata.pending_retention_duration = None;
    metadata.pending_last_row_id = None;
    metadata.pending_scanned_rows = 0;
    metadata.pending_deleted_rows = 0;
    metadata.pending_skipped_rows = 0;
    Ok(true)
}

pub(super) fn preserve_pending_duration_before_alter(
    metadata: &mut RetentionPolicyMeta,
    new_duration: &str,
) {
    let (Some(cutoff_us), None) = (
        metadata.pending_cutoff_us,
        &metadata.pending_retention_duration,
    ) else {
        return;
    };
    let Ok(enforce_at) = super::timestamp_from_micros(cutoff_us) else {
        return;
    };
    // Legacy windows first try the duration already configured for the cutoff.
    metadata.pending_retention_duration = [metadata.retention_duration.as_str(), new_duration]
        .into_iter()
        .find(|duration| super::retention_delete_before(enforce_at, duration).is_ok())
        .map(str::to_owned);
}

pub(super) fn replay_pending(
    cassie: &Cassie,
    owner: &RetentionOwner,
    metadata: RetentionPolicyMeta,
    at: &str,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    // Parse the requested AT value for SQL validation, but keep the durable
    // original DUE AT instant while a scheduled window is unfinished.
    let _requested_at = super::parse_timestamp(at)?;
    enforce_window(cassie, owner, metadata, Ok(true), controls)
}

fn enforce_window(
    cassie: &Cassie,
    owner: &RetentionOwner,
    mut metadata: RetentionPolicyMeta,
    due: Result<bool, QueryError>,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let window = due.and_then(|is_due| {
        is_due
            .then(|| prepare_pending_window(&mut metadata))
            .transpose()
    });
    let attempted = metadata.clone();
    let outcome = window.and_then(|window| {
        window.map_or(Ok(0), |window| {
            stage_and_publish_batch(cassie, metadata, &window, controls)
        })
    });
    if let Err(error) = &outcome {
        persist_failure(cassie, owner, &attempted, error, controls);
    }
    outcome.and_then(|deleted| command_count(deleted, controls))
}

struct PendingWindow {
    cutoff_us: i64,
    enforce_at: time::OffsetDateTime,
    delete_before: time::OffsetDateTime,
}

fn prepare_pending_window(metadata: &mut RetentionPolicyMeta) -> Result<PendingWindow, QueryError> {
    let cutoff_us = metadata.pending_cutoff_us.ok_or_else(|| {
        QueryError::General("scheduled retention has no pending cutoff".to_owned())
    })?;
    let enforce_at = super::timestamp_from_micros(cutoff_us)?;
    let duration = metadata
        .pending_retention_duration
        .as_deref()
        .unwrap_or(&metadata.retention_duration);
    let delete_before = super::retention_delete_before(enforce_at, duration)?;
    if metadata.pending_retention_duration.is_none() {
        metadata.pending_retention_duration = Some(metadata.retention_duration.clone());
    }
    Ok(PendingWindow {
        cutoff_us,
        enforce_at,
        delete_before,
    })
}

struct StagedRetentionRows {
    batch: crate::app::StatementMutationBatch,
    scanned: u64,
    deleted: u64,
    skipped: u64,
    last_row_id: Option<String>,
    has_more: bool,
}

fn stage_and_publish_batch(
    cassie: &Cassie,
    mut metadata: RetentionPolicyMeta,
    window: &PendingWindow,
    controls: &QueryExecutionControls,
) -> Result<u64, QueryError> {
    if cassie
        .midge
        .collection_uses_column_store(&metadata.collection)
        .map_err(QueryError::from)?
    {
        return Err(QueryError::General(
            "scheduled retention requires row storage".to_owned(),
        ));
    }
    let staged = stage_retention_rows(cassie, &metadata, window.delete_before, controls)?;
    let has_more = staged.has_more;

    metadata.pending_scanned_rows = metadata
        .pending_scanned_rows
        .checked_add(staged.scanned)
        .ok_or_else(|| QueryError::General("scheduled retention counter overflow".to_owned()))?;
    metadata.pending_deleted_rows = metadata
        .pending_deleted_rows
        .checked_add(staged.deleted)
        .ok_or_else(|| QueryError::General("scheduled retention counter overflow".to_owned()))?;
    metadata.pending_skipped_rows = metadata
        .pending_skipped_rows
        .checked_add(staged.skipped)
        .ok_or_else(|| QueryError::General("scheduled retention counter overflow".to_owned()))?;
    metadata.pending_last_row_id = if has_more { staged.last_row_id } else { None };
    metadata.state = crate::catalog::RetentionPolicyState::Ready;
    metadata.last_error = None;
    if !has_more {
        complete_cutoff(&mut metadata, window.cutoff_us, window.enforce_at)?;
    }
    #[cfg(test)]
    super::ownership_tests::reach(super::ownership_tests::Boundary::BeforeBatchPublication);
    controls.check_interruption().map_err(QueryError::from)?;
    let policy_name = metadata.name.clone();
    let (database, key, value) = cassie
        .midge
        .retention_policy_data_write(&metadata)
        .map_err(QueryError::from)?;
    cassie
        .publish_statement_batch_with_data_writes(
            staged.batch,
            controls,
            database,
            vec![(key, Some(value))],
        )
        .map_err(QueryError::from)?;
    cassie.catalog.register_retention_policy(metadata);
    cassie
        .runtime
        .record_retention_enforcement(policy_name, staged.deleted, staged.skipped);
    Ok(staged.deleted)
}

fn complete_cutoff(
    metadata: &mut RetentionPolicyMeta,
    cutoff_us: i64,
    enforce_at: time::OffsetDateTime,
) -> Result<(), QueryError> {
    metadata.last_successful_cutoff_us = Some(cutoff_us);
    metadata.last_deleted_rows = metadata.pending_deleted_rows;
    metadata.last_skipped_rows = metadata.pending_skipped_rows;
    metadata.last_enforced_ms = Some(super::timestamp_millis(enforce_at));
    metadata.pending_cutoff_us = None;
    metadata.pending_retention_duration = None;
    metadata.pending_last_row_id = None;
    metadata.pending_scanned_rows = 0;
    metadata.pending_deleted_rows = 0;
    metadata.pending_skipped_rows = 0;
    let next_due = metadata
        .next_due_at_us
        .unwrap_or(cutoff_us)
        .checked_add(MICROS_PER_DAY)
        .ok_or_else(|| QueryError::General("next retention due time overflow".to_owned()))?;
    metadata.next_due_at_us = Some(next_due);
    Ok(())
}

fn stage_retention_rows(
    cassie: &Cassie,
    metadata: &RetentionPolicyMeta,
    delete_before: time::OffsetDateTime,
    controls: &QueryExecutionControls,
) -> Result<StagedRetentionRows, QueryError> {
    let batch = cassie.new_statement_batch(None).map_err(QueryError::from)?;
    let start = metadata
        .pending_last_row_id
        .as_ref()
        .map(|id| OrderedRowBound {
            id: id.clone(),
            inclusive: false,
        });
    let mut cursor = cassie
        .midge
        .open_controlled_ordered_row_cursor(
            OrderedRowScanRequest {
                collection: &metadata.collection,
                decode: RowDecode::Full,
                start_bound: start.as_ref(),
                end_bound: None,
                reverse: false,
                limit: Some(BATCH_ROWS.saturating_add(1)),
            },
            &controls.storage_request(),
        )
        .map_err(QueryError::from)?;
    let mut staged = StagedRetentionRows {
        batch,
        scanned: 0,
        deleted: 0,
        skipped: 0,
        last_row_id: metadata.pending_last_row_id.clone(),
        has_more: false,
    };
    let batch_rows = u64::try_from(BATCH_ROWS).map_err(|_| {
        QueryError::General("scheduled retention batch size exceeds u64".to_owned())
    })?;
    while staged.scanned < batch_rows {
        let Some(accounted) = cursor
            .next_accounted_document(&cassie.midge, &controls.storage_request())
            .map_err(QueryError::from)?
        else {
            break;
        };
        let (document, _memory) = accounted.into_parts();
        staged.scanned = increment(staged.scanned)?;
        staged.last_row_id = Some(document.id.clone());
        account_retention_row(
            cassie,
            &mut staged,
            metadata,
            &document,
            delete_before,
            controls,
        )?;
    }
    staged.has_more = cursor
        .next_accounted_document(&cassie.midge, &controls.storage_request())
        .map_err(QueryError::from)?
        .is_some();
    Ok(staged)
}

fn account_retention_row(
    cassie: &Cassie,
    staged: &mut StagedRetentionRows,
    metadata: &RetentionPolicyMeta,
    document: &cassie_storage::adapter::DocumentRef,
    delete_before: time::OffsetDateTime,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    let Some(value) = document.payload.get(&metadata.timestamp_field) else {
        staged.skipped = increment(staged.skipped)?;
        return Ok(());
    };
    let Some(timestamp) = value
        .as_str()
        .and_then(|raw| super::parse_timestamp(raw).ok())
    else {
        staged.skipped = increment(staged.skipped)?;
        return Ok(());
    };
    if timestamp >= delete_before
        || staged
            .batch
            .session()
            .document_change(&metadata.collection, &document.id)
            .is_some_and(|change| matches!(change, crate::app::TransactionRowChange::Delete))
    {
        return Ok(());
    }
    match super::super::dml_referential_actions::delete_existing_row(
        cassie,
        Some(staged.batch.session()),
        &metadata.collection,
        &document.id,
        &document.payload,
        controls,
    )? {
        super::super::dml_referential_actions::DeleteOutcome::Deleted(true) => {
            staged.deleted = increment(staged.deleted)?;
        }
        super::super::dml_referential_actions::DeleteOutcome::Restricted(_) => {
            staged.skipped = increment(staged.skipped)?;
        }
        super::super::dml_referential_actions::DeleteOutcome::Deleted(false) => {}
    }
    Ok(())
}

fn increment(value: u64) -> Result<u64, QueryError> {
    value
        .checked_add(1)
        .ok_or_else(|| QueryError::General("scheduled retention count overflow".to_owned()))
}

fn command_count(
    deleted: u64,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let mut output = QueryResult::try_builder(controls)?;
    super::super::command_output::set_counted(&mut output, "ENFORCE RETENTION", deleted)?;
    Ok(output.finish()?)
}

/// Publish only failure diagnostics against the verified current owner.
/// A failed first batch can also establish its intended cutoff.
fn persist_failure(
    cassie: &Cassie,
    owner: &RetentionOwner,
    attempted: &RetentionPolicyMeta,
    error: &QueryError,
    controls: &QueryExecutionControls,
) {
    let message = error.to_string();
    cassie
        .runtime
        .record_retention_error(attempted.name.clone(), message.clone());
    let Ok(Some(mut current)) = owner.reload(cassie, controls) else {
        return;
    };
    if current.pending_cutoff_us.is_none()
        && attempted.pending_last_row_id.is_none()
        && current.last_successful_cutoff_us == attempted.last_successful_cutoff_us
        && current.next_due_at_us == attempted.next_due_at_us
        && current.schedule_state == attempted.schedule_state
    {
        current.pending_cutoff_us = attempted.pending_cutoff_us;
    }
    if current.pending_cutoff_us.is_some()
        && current.pending_cutoff_us == attempted.pending_cutoff_us
        && current.pending_retention_duration.is_none()
    {
        current
            .pending_retention_duration
            .clone_from(&attempted.pending_retention_duration);
    }
    current.state = crate::catalog::RetentionPolicyState::Error;
    current.last_error = Some(message.clone());
    current.last_failure = Some(message);
    let _ = super::publish_policy(cassie, current);
}
