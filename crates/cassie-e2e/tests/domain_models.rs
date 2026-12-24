// Consolidated integration suite: domain_models.
// Shared fixtures live in tests/support; former test targets remain named modules.

use cassie_test_support::support_sql;
#[path = "support/time_series_evidence.rs"]
mod support_time_series_evidence;

// Formerly tests/time_series_index_completeness.rs.
#[path = "domain_models/time_series/indexes/time_series_index_completeness.rs"]
mod time_series_index_completeness;

// Formerly tests/time_series_indexes.rs.
#[path = "domain_models/time_series/indexes/time_series_indexes/mod.rs"]
mod time_series_indexes;

#[path = "domain_models/time_series/indexes/time_series_every_timestamp.rs"]
mod time_series_every_timestamp;

#[path = "domain_models/time_series/indexes/time_series_bounded_reads.rs"]
mod time_series_bounded_reads;

#[path = "domain_models/time_series/indexes/time_series_typed_columns.rs"]
mod time_series_typed_columns;

// Formerly tests/time_series_retention.rs.
#[path = "domain_models/time_series/retention/time_series_retention.rs"]
mod time_series_retention;
// Formerly tests/time_series_rollups.rs.
#[path = "domain_models/time_series/rollups/time_series_rollups/mod.rs"]
mod time_series_rollups;

#[path = "domain_models/time_series/partitions/time_series_partition_delimiters.rs"]
mod time_series_partition_delimiters;

#[path = "support/read_equivalence.rs"]
mod support_read_equivalence;

#[path = "domain_models/time_series/rollups/boolean_predicates.rs"]
mod rollup_boolean_predicates;

#[path = "domain_models/time_series/rollups/nested_aggregate_match.rs"]
mod rollup_nested_aggregate_match;

#[path = "domain_models/time_series/rollups/filtered_rollup_roundtrip.rs"]
mod rollup_filtered_roundtrip;

#[path = "domain_models/time_series/rollups/rollup_staged_writes.rs"]
mod rollup_staged_writes;
use cassie_test_support::support_sql_fixture;

#[path = "domain_models/time_series/queries/column_time_series_read_equivalence.rs"]
mod column_time_series_read_equivalence;

#[path = "domain_models/time_series/queries/calendar_dashboard.rs"]
mod calendar_dashboard;

#[path = "domain_models/time_series/qualification.rs"]
mod time_series_qualification;

#[path = "domain_models/time_series/mixed_workload.rs"]
mod time_series_mixed_workload;
