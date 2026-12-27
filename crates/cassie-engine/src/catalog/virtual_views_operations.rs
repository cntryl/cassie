//! The rows of the views about rollups, maintenance and retention.
use super::{int_value, optional_string, optional_timestamp_value, string, Catalog, VirtualRow};

pub(super) fn pg_rollups_rows(catalog: &Catalog) -> Vec<VirtualRow> {
    catalog
        .list_rollups()
        .into_iter()
        .map(|rollup| {
            vec![
                string("rollup_name", rollup.name),
                string("source_collection", rollup.source_collection),
                string("output_collection", rollup.output_collection),
                string("state", rollup.state.as_str()),
                int_value("lag_rows", rollup.refresh_cursor.lag_rows),
                string("bucket_expr", rollup.bucket_expr),
            ]
        })
        .collect()
}

pub(super) fn pg_maintenance_debt_rows(catalog: &Catalog) -> Vec<VirtualRow> {
    catalog
        .list_maintenance_debts()
        .into_iter()
        .map(|debt| {
            vec![
                string("collection", debt.collection),
                string("artifact", debt.artifact),
                int_value("target_generation", debt.target_generation),
                int_value("retry_count", debt.retry_count),
                string("last_error", debt.last_error.unwrap_or_default()),
                string("fallback_reason", debt.fallback_reason),
            ]
        })
        .collect()
}

pub(super) fn pg_operational_assignments_rows(catalog: &Catalog) -> Vec<VirtualRow> {
    catalog
        .list_operational_assignments()
        .into_iter()
        .map(|assignment| {
            vec![
                string("assignment_id", assignment.assignment_id),
                string("node_id", assignment.node_id),
                string("projection_id", assignment.projection_id),
                string("tenant", assignment.tenant.unwrap_or_default()),
                string(
                    "partition_key",
                    assignment.partition_key.unwrap_or_default(),
                ),
                int_value("generation", assignment.generation),
                string("state", assignment.state.as_str()),
                string("routing_hint", assignment.routing_hint.unwrap_or_default()),
                int_value("updated_ms", assignment.updated_ms),
            ]
        })
        .collect()
}

pub(super) fn pg_retention_policies_rows(catalog: &Catalog) -> Vec<VirtualRow> {
    catalog
        .list_retention_policies()
        .into_iter()
        .map(|policy| {
            vec![
                string("policy_name", policy.name),
                string("collection", policy.collection),
                string("timestamp_field", policy.timestamp_field),
                string("retention_duration", policy.retention_duration),
                string("enforcement_mode", policy.enforcement_mode.as_str()),
                string("state", policy.state.as_str()),
                int_value(
                    "last_enforced_ms",
                    policy.last_enforced_ms.unwrap_or_default(),
                ),
                int_value("last_deleted_rows", policy.last_deleted_rows),
                int_value("last_skipped_rows", policy.last_skipped_rows),
                string("last_error", policy.last_error.unwrap_or_default()),
                string("schedule_state", policy.schedule_state.as_str()),
                optional_timestamp_value("next_due_at", policy.next_due_at_us),
                optional_timestamp_value("pending_cutoff", policy.pending_cutoff_us),
                int_value("pending_scanned_rows", policy.pending_scanned_rows),
                int_value("pending_deleted_rows", policy.pending_deleted_rows),
                int_value("pending_skipped_rows", policy.pending_skipped_rows),
                optional_timestamp_value(
                    "last_successful_cutoff",
                    policy.last_successful_cutoff_us,
                ),
                optional_string("last_failure", policy.last_failure),
            ]
        })
        .collect()
}
