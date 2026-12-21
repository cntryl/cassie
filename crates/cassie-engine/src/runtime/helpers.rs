use super::{
    observation_is_outlier, recompute_feedback_confidence, stable_fingerprint,
    RuntimeFeedbackObservation, RuntimeFeedbackRecord, RuntimeFeedbackState,
};

#[must_use]
pub fn sql_fingerprint(statement: &crate::sql::ast::ParsedStatement) -> u64 {
    stable_fingerprint(&statement.statement)
}

pub(super) fn apply_feedback_observation(
    record: &mut RuntimeFeedbackRecord,
    observation: &RuntimeFeedbackObservation,
    now_ms: u64,
) {
    record.executions = record.executions.saturating_add(1);
    record.rows_in_total = record.rows_in_total.saturating_add(observation.rows_in);
    record.rows_out_total = record.rows_out_total.saturating_add(observation.rows_out);
    record.elapsed_ms_total = record
        .elapsed_ms_total
        .saturating_add(observation.elapsed_ms);
    record.storage_reads_total = record
        .storage_reads_total
        .saturating_add(observation.storage_reads);
    record.storage_writes_total = record
        .storage_writes_total
        .saturating_add(observation.storage_writes);
    record.temp_writes_total = record
        .temp_writes_total
        .saturating_add(observation.temp_writes);
    record.candidate_count_total = record
        .candidate_count_total
        .saturating_add(observation.candidate_count);
    record.result_count_total = record
        .result_count_total
        .saturating_add(observation.result_count);
    if let Some(error_class) = observation.error_class.as_ref() {
        record.errors_total = record.errors_total.saturating_add(1);
        record.last_error_class = Some(error_class.clone());
    }
    if observation_is_outlier(record, observation) {
        record.outlier_samples = record.outlier_samples.saturating_add(1);
    } else {
        record.stable_samples = record.stable_samples.saturating_add(1);
        record.stable_rows_in_total = record
            .stable_rows_in_total
            .saturating_add(observation.rows_in);
        record.stable_rows_out_total = record
            .stable_rows_out_total
            .saturating_add(observation.rows_out);
        record.stable_elapsed_ms_total = record
            .stable_elapsed_ms_total
            .saturating_add(observation.elapsed_ms);
        record.stable_storage_reads_total = record
            .stable_storage_reads_total
            .saturating_add(observation.storage_reads);
        record.stable_storage_writes_total = record
            .stable_storage_writes_total
            .saturating_add(observation.storage_writes);
        record.stable_temp_writes_total = record
            .stable_temp_writes_total
            .saturating_add(observation.temp_writes);
        record.stable_candidate_count_total = record
            .stable_candidate_count_total
            .saturating_add(observation.candidate_count);
        record.stable_result_count_total = record
            .stable_result_count_total
            .saturating_add(observation.result_count);
        if observation.spilled {
            record.spill_samples = record.spill_samples.saturating_add(1);
        }
        if observation.memory_pressure {
            record.memory_pressure_samples = record.memory_pressure_samples.saturating_add(1);
        }
    }
    if record.first_seen_ms == 0 {
        record.first_seen_ms = now_ms;
    }
    record.last_seen_ms = now_ms;
    recompute_feedback_confidence(record);
}

pub(super) fn prune_feedback_by_age(
    feedback: &mut RuntimeFeedbackState,
    now_ms: u64,
    ttl_seconds: u64,
) -> u64 {
    if ttl_seconds == 0 {
        return 0;
    }

    let ttl_ms = ttl_seconds.saturating_mul(1_000);
    let expired = feedback
        .entries
        .iter()
        .filter(|(_, record)| now_ms.saturating_sub(record.last_seen_ms) > ttl_ms)
        .map(|(key, _)| key.clone())
        .collect::<Vec<_>>();

    for key in &expired {
        feedback.entries.remove(key);
        if let Some(position) = feedback.order.iter().position(|entry| entry == key) {
            feedback.order.remove(position);
        }
        if !feedback.pending_deletes.contains(key) {
            feedback.pending_deletes.push(key.clone());
        }
    }

    u64::try_from(expired.len()).unwrap_or(u64::MAX)
}
