// Consolidated integration suite: storage_indexes.
// Shared fixtures live in tests/support; former test targets remain named modules.

#[cfg(feature = "replay-benchmark-observation")]
#[path = "storage_indexes/storage/buffered_model_writes.rs"]
mod buffered_model_writes;

#[path = "storage_indexes/storage/columnar_lifecycle.rs"]
mod columnar_lifecycle;
#[path = "storage_indexes/storage/in_memory.rs"]
mod in_memory;
#[path = "support/data_dir.rs"]
mod support_data_dir;
#[path = "support/executor.rs"]
mod support_executor;
#[path = "support/local_storage.rs"]
mod support_local_storage;
use cassie_test_support::support_sql;
use cassie_test_support::support_temp_dirs;

#[path = "support/database_image_generation.rs"]
mod support_database_image_generation;

#[path = "storage_indexes/databases/image_generation.rs"]
mod database_image_generation;

#[path = "storage_indexes/storage/layout_admission.rs"]
mod layout_marker_admission;
#[path = "support/storage_family_snapshot.rs"]
mod support_storage_family_snapshot;

// Formerly tests/index_publication_recovery.rs.
#[path = "storage_indexes/indexes/index_publication_recovery.rs"]
mod index_publication_recovery;

// Formerly tests/integration_sql_scalar_index_lexkey.rs.
#[path = "storage_indexes/indexes/scalar_index_lexkey.rs"]
mod integration_sql_scalar_index_lexkey;
// Formerly tests/integration_sql_scalar_indexes.rs.
#[path = "storage_indexes/indexes/scalar_indexes/mod.rs"]
mod integration_sql_scalar_indexes;

// Index DDL resolves delimited column names with the same exactness as queries.
#[path = "storage_indexes/indexes/index_field_case.rs"]
mod index_field_case;

#[path = "storage_indexes/indexes/composite_scalar_index_correctness.rs"]
mod composite_scalar_index_correctness;

#[path = "storage_indexes/indexes/evaluated_indexes/mod.rs"]
mod evaluated_indexes;

// Column-authoritative storage: no-row-blob invariant, corruption and cross-mode atomicity.
#[path = "storage_indexes/column_store/mod.rs"]
mod column_store_authority;

// Formerly tests/key_encoding_segment_compaction.rs.
#[path = "storage_indexes/key_codec/key_encoding_segment_compaction.rs"]
mod key_encoding_segment_compaction;

// Formerly tests/midge_baseline_database_families.rs.
#[path = "storage_indexes/storage/midge_baseline_database_families.rs"]
mod midge_baseline_database_families;

// Formerly tests/midge_error_paths.rs.
#[path = "storage_indexes/storage/midge_error_paths.rs"]
mod midge_error_paths;

// Formerly tests/midge_layout_bootstrap.rs.
#[path = "storage_indexes/storage/midge_layout_bootstrap.rs"]
mod midge_layout_bootstrap;

// Formerly tests/midge_legacy_migration.rs.
#[path = "storage_indexes/storage/midge_legacy_migration.rs"]
mod midge_legacy_migration;

// Formerly tests/midge_metadata_stats.rs.
#[path = "storage_indexes/storage/midge_metadata_stats.rs"]
mod midge_metadata_stats;

// Formerly tests/midge_namespace_hydration.rs.
#[path = "storage_indexes/storage/midge_namespace_hydration.rs"]
mod midge_namespace_hydration;

// Formerly tests/midge_row_blob_layout.rs.
#[path = "storage_indexes/row_codec/midge_row_blob_layout.rs"]
mod midge_row_blob_layout;

// Formerly tests/operational_ownership.rs.
#[path = "storage_indexes/ownership/operational_ownership.rs"]
mod operational_ownership;

// Formerly tests/snapshot_restore.rs.
#[path = "storage_indexes/snapshots/snapshot_restore.rs"]
mod snapshot_restore;

// Formerly tests/storage_integrity.rs.
#[path = "storage_indexes/integrity/storage_integrity.rs"]
mod storage_integrity;

// Formerly tests/scalar_index_redundant_bounds.rs.
#[path = "storage_indexes/indexes/scalar_index_redundant_bounds.rs"]
mod scalar_index_redundant_bounds;

#[path = "storage_indexes/indexes/column_index_date_extremes.rs"]
mod column_index_date_extremes;

// A user-declared `id` column is an ordinary stored field: only `_id` names
// the internal row identity, so column-index coverage and projection must
// treat a declared `id` like any other column.
#[path = "storage_indexes/indexes/column_index_dates.rs"]
mod column_index_dates;

#[path = "storage_indexes/indexes/column_index_declared_id.rs"]
mod column_index_declared_id;

#[path = "storage_indexes/indexes/column_index_minmax.rs"]
mod column_index_minmax;

#[path = "storage_indexes/indexes/uuid_bytea_scalar_indexes.rs"]
mod uuid_bytea_scalar_indexes;

#[path = "storage_indexes/storage/column_name_reuse_resolution.rs"]
mod column_name_reuse_resolution;

#[path = "storage_indexes/indexes/row_blob_array_bounds.rs"]
mod row_blob_array_bounds;

#[path = "support/read_equivalence.rs"]
mod support_read_equivalence;

#[path = "storage_indexes/read_paths/scalar_read_equivalence.rs"]
mod scalar_read_equivalence;
#[path = "storage_indexes/read_paths/session_input.rs"]
mod session_input;
#[path = "storage_indexes/read_paths/stored_spellings.rs"]
mod stored_spellings;
#[path = "support/sql_fixture.rs"]
mod support_sql_fixture;

#[path = "storage_indexes/read_paths/filtered_order_read.rs"]
mod filtered_order_read;
#[path = "storage_indexes/read_paths/ordered_cursor.rs"]
mod ordered_cursor;

#[path = "storage_indexes/types/temporal/instant_equality.rs"]
mod types_temporal_instant_equality;

#[path = "storage_indexes/storage/midge_release_051.rs"]
mod midge_release_051;

#[path = "storage_indexes/constraints/namespace_backing.rs"]
mod constraint_namespace_backing;

// Column changes keep indexes current and a startup repair never stops the server (#2029).
#[path = "storage_indexes/indexes/column_change_index_currency.rs"]
mod column_change_index_currency;

#[path = "storage_indexes/indexes/sequence_owner_rename_restart.rs"]
mod sequence_owner_rename_restart;

#[path = "storage_indexes/indexes/sequence_legacy_name_restart.rs"]
mod sequence_legacy_name_restart;

#[path = "storage_indexes/storage/materialized_view_column_list_restart.rs"]
mod materialized_view_column_list_restart;

#[path = "support/catalog_directory.rs"]
mod support_catalog_directory;
#[path = "support/constraint_namespace.rs"]
mod support_constraint_namespace;

#[path = "storage_indexes/indexes/index_column_rename_restart.rs"]
mod index_column_rename_restart;
