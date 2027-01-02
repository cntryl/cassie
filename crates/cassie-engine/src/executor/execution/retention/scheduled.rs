#[path = "scheduled/indexed.rs"]
mod indexed;

use super::super::{Cassie, QueryError};
use super::ownership::RetentionOwner;
use super::Attempt;
use crate::app::UnsessionedRowClaim;
use crate::catalog::{RetentionPolicyMeta, RetentionPolicyState, RetentionScheduleState};
use cassie_maintenance::retention::{
    self as maintenance, CutoffCompletionInput, DueWindowPreparation, FailureProgressInput,
    PendingWindowProgress, ScheduleState,
};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::QueryResult;
use cassie_storage::adapter::QueryStorageRequest;
use cassie_storage::adapter::{OrderedRowBound, OrderedRowScanRequest, RowDecode};

/// The most expired rows that one call deletes or skips. Rows that are kept do
/// not count, so that an expired row is found wherever it is stored.
pub(super) const BATCH_ROWS: usize = 256;

pub(super) fn enforce_due(
    cassie: &Cassie,
    owner: &RetentionOwner,
    mut metadata: RetentionPolicyMeta,
    claim: &UnsessionedRowClaim<'_>,
    due_at: &str,
    controls: &QueryExecutionControls,
) -> Result<Attempt<QueryResult>, QueryError> {
    let tick = super::parse_timestamp(due_at)?;
    let due = prepare_due_window(&mut metadata, tick);
    enforce_window(cassie, owner, metadata, claim, due, controls)
}

fn prepare_due_window(
    metadata: &mut RetentionPolicyMeta,
    tick: time::OffsetDateTime,
) -> Result<bool, QueryError> {
    let schedule = maintenance_schedule_state(metadata.schedule_state);
    match maintenance::due_window_preparation(
        schedule,
        metadata.pending_cutoff_us,
        metadata.next_due_at_us,
    ) {
        DueWindowPreparation::NoSchedule => Err(QueryError::General(format!(
            "retention policy '{}' has no schedule",
            metadata.name
        ))),
        DueWindowPreparation::NotDue => Ok(false),
        DueWindowPreparation::ContinuePending => Ok(true),
        DueWindowPreparation::MissingNextDue => Err(QueryError::General(format!(
            "retention policy '{}' is missing its next due time",
            metadata.name
        ))),
        DueWindowPreparation::CheckDueAt(next_due_at_us) => {
            let _next_due = super::timestamp_from_micros(next_due_at_us)?;
            if !maintenance::is_due_at(tick.unix_timestamp_nanos(), next_due_at_us) {
                return Ok(false);
            }
            apply_pending_window_progress(
                metadata,
                PendingWindowProgress::start(super::timestamp_micros(tick)?),
            );
            Ok(true)
        }
    }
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
    metadata.pending_retention_duration = maintenance::preferred_legacy_pending_duration(
        &metadata.retention_duration,
        new_duration,
        |duration| super::retention_delete_before(enforce_at, duration).is_ok(),
    )
    .map(str::to_owned);
}

pub(super) fn replay_pending(
    cassie: &Cassie,
    owner: &RetentionOwner,
    metadata: RetentionPolicyMeta,
    claim: &UnsessionedRowClaim<'_>,
    at: &str,
    controls: &QueryExecutionControls,
) -> Result<Attempt<QueryResult>, QueryError> {
    // Parse the requested AT value for SQL validation, but keep the durable
    // original DUE AT instant while a scheduled window is unfinished.
    let _requested_at = super::parse_timestamp(at)?;
    enforce_window(cassie, owner, metadata, claim, Ok(true), controls)
}

fn enforce_window(
    cassie: &Cassie,
    owner: &RetentionOwner,
    mut metadata: RetentionPolicyMeta,
    claim: &UnsessionedRowClaim<'_>,
    due: Result<bool, QueryError>,
    controls: &QueryExecutionControls,
) -> Result<Attempt<QueryResult>, QueryError> {
    let window = due.and_then(|is_due| {
        is_due
            .then(|| prepare_pending_window(&mut metadata))
            .transpose()
    });
    let attempted = metadata.clone();
    let outcome = window.and_then(|window| {
        window.map_or(Ok(Attempt::Finished(0)), |window| {
            stage_and_publish_batch(cassie, metadata, claim, &window, controls)
        })
    });
    if let Err(error) = &outcome {
        persist_failure(cassie, owner, &attempted, error, controls);
    }
    match outcome? {
        Attempt::Finished(deleted) => command_count(deleted, controls).map(Attempt::Finished),
        Attempt::Blocked(rows) => Ok(Attempt::Blocked(rows)),
    }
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
    let duration = maintenance::effective_pending_duration(
        metadata.pending_retention_duration.as_deref(),
        &metadata.retention_duration,
    );
    let delete_before = super::retention_delete_before(enforce_at, duration.value)?;
    if duration.capture_configured {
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
    children: super::super::dml_referential_actions::ChildRows,
    scanned: u64,
    deleted: u64,
    skipped: u64,
    deleted_ids: Vec<String>,
    /// The expired rows of the batch.
    expired: usize,
    last_row_id: Option<String>,
    has_more: bool,
}

impl StagedRetentionRows {
    fn new(cassie: &Cassie, last_row_id: Option<String>) -> Result<Self, QueryError> {
        Ok(Self {
            batch: cassie.new_statement_batch(None).map_err(QueryError::from)?,
            children: super::super::dml_referential_actions::ChildRows::default(),
            scanned: 0,
            deleted: 0,
            skipped: 0,
            deleted_ids: Vec::new(),
            expired: 0,
            last_row_id,
            has_more: false,
        })
    }
}

fn stage_and_publish_batch(
    cassie: &Cassie,
    mut metadata: RetentionPolicyMeta,
    claim: &UnsessionedRowClaim<'_>,
    window: &PendingWindow,
    controls: &QueryExecutionControls,
) -> Result<Attempt<u64>, QueryError> {
    if cassie
        .midge
        .collection_uses_column_store(&metadata.collection)
        .map_err(QueryError::from)?
    {
        return Err(QueryError::General(
            "scheduled retention requires row storage".to_owned(),
        ));
    }
    let staged = match indexed::stage_rows(cassie, &metadata, window.delete_before, controls)? {
        Some(staged) => staged,
        None => stage_retention_rows(cassie, &metadata, window.delete_before, controls)?,
    };
    let ids = staged.deleted_ids.iter().map(String::as_str);
    if let Some(rows) = cassie.blocked_rows(claim, &metadata.collection, ids, controls)? {
        return Ok(Attempt::Blocked(rows));
    }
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
    metadata.state = RetentionPolicyState::Ready;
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
    Ok(Attempt::Finished(staged.deleted))
}

fn complete_cutoff(
    metadata: &mut RetentionPolicyMeta,
    cutoff_us: i64,
    enforce_at: time::OffsetDateTime,
) -> Result<(), QueryError> {
    let completed = maintenance::complete_cutoff(CutoffCompletionInput {
        cutoff_us,
        enforce_at_ms: super::timestamp_millis(enforce_at),
        next_due_at_us: metadata.next_due_at_us,
        pending_deleted: metadata.pending_deleted_rows,
        pending_skipped: metadata.pending_skipped_rows,
    })
    .map_err(|_| QueryError::General("next retention due time overflow".to_owned()))?;
    metadata.last_successful_cutoff_us = completed.last_successful_cutoff_us;
    metadata.last_deleted_rows = completed.last_deleted;
    metadata.last_skipped_rows = completed.last_skipped;
    metadata.last_enforced_ms = completed.last_enforced_ms;
    metadata.pending_cutoff_us = None;
    metadata.pending_retention_duration = None;
    metadata.pending_last_row_id = None;
    metadata.pending_scanned_rows = completed.pending_scanned;
    metadata.pending_deleted_rows = completed.pending_deleted;
    metadata.pending_skipped_rows = completed.pending_skipped;
    metadata.next_due_at_us = completed.next_due_at_us;
    Ok(())
}

fn stage_retention_rows(
    cassie: &Cassie,
    metadata: &RetentionPolicyMeta,
    delete_before: time::OffsetDateTime,
    controls: &QueryExecutionControls,
) -> Result<StagedRetentionRows, QueryError> {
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
                limit: None,
            },
            &controls.storage_request(),
        )
        .map_err(QueryError::from)?;
    let mut staged = StagedRetentionRows::new(cassie, metadata.pending_last_row_id.clone())?;
    while staged.expired < BATCH_ROWS {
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
    let Some(expired) = super::explicit_scan::retention_json_before(value, delete_before) else {
        staged.skipped = increment(staged.skipped)?;
        return Ok(());
    };
    if !expired {
        return Ok(());
    }
    staged.expired += 1;
    // The delete of an earlier row can have cascaded to this one.
    if staged
        .batch
        .session()
        .document_change(&metadata.collection, &document.id)
        .is_some_and(|change| matches!(change, crate::app::TransactionRowChange::Delete))
    {
        staged.deleted = increment(staged.deleted)?;
        staged.deleted_ids.push(document.id.clone());
        return Ok(());
    }
    let outcome = super::super::dml_referential_actions::delete_existing_row(
        &super::super::dml_referential_actions::ReferentialScope {
            cassie,
            session: Some(staged.batch.session()),
            controls,
            children: &staged.children,
        },
        &metadata.collection,
        &document.id,
        &document.payload,
    )?;
    match outcome {
        super::super::dml_referential_actions::DeleteOutcome::Deleted(true) => {
            staged.deleted = increment(staged.deleted)?;
            staged.deleted_ids.push(document.id.clone());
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
    let progress = maintenance::failure_progress(FailureProgressInput {
        current_cutoff_us: current.pending_cutoff_us,
        current_duration: current.pending_retention_duration.take(),
        current_last_successful_cutoff_us: current.last_successful_cutoff_us,
        current_next_due_at_us: current.next_due_at_us,
        current_schedule: maintenance_schedule_state(current.schedule_state),
        attempted_cutoff_us: attempted.pending_cutoff_us,
        attempted_duration: attempted.pending_retention_duration.as_deref(),
        attempted_last_row_id: attempted.pending_last_row_id.as_deref(),
        attempted_last_successful_cutoff_us: attempted.last_successful_cutoff_us,
        attempted_next_due_at_us: attempted.next_due_at_us,
        attempted_schedule: maintenance_schedule_state(attempted.schedule_state),
    });
    current.pending_cutoff_us = progress.cutoff_us;
    current.pending_retention_duration = progress.duration;
    current.state = RetentionPolicyState::Error;
    current.last_error = Some(message.clone());
    current.last_failure = Some(message);
    let _ = super::publish_policy(cassie, current);
}

fn apply_pending_window_progress(
    metadata: &mut RetentionPolicyMeta,
    progress: PendingWindowProgress,
) {
    metadata.pending_cutoff_us = progress.cutoff_us;
    metadata.pending_retention_duration = progress.retention_duration;
    metadata.pending_last_row_id = progress.last_row_id;
    metadata.pending_scanned_rows = progress.scanned;
    metadata.pending_deleted_rows = progress.deleted;
    metadata.pending_skipped_rows = progress.skipped;
}

fn maintenance_schedule_state(state: RetentionScheduleState) -> ScheduleState {
    match state {
        RetentionScheduleState::Unscheduled => ScheduleState::Unscheduled,
        RetentionScheduleState::Active => ScheduleState::Active,
        RetentionScheduleState::Suspended => ScheduleState::Suspended,
    }
}
