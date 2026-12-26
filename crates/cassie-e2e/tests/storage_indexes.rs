// storage_indexes: one suite per subsystem; shared fixtures stay in support/.

use cassie_test_support::support_pgwire;
use cassie_test_support::support_sql;
use cassie_test_support::support_sql_fixture;
use cassie_test_support::support_sql_script;
use cassie_test_support::support_temp_dirs;
use cassie_test_support::support_wire_sessions;

#[path = "support/array_order.rs"]
mod support_array_order;
#[path = "support/catalog_directory.rs"]
mod support_catalog_directory;
#[path = "support/constraint_namespace.rs"]
mod support_constraint_namespace;
#[path = "support/data_dir.rs"]
mod support_data_dir;
#[path = "support/database_image_generation.rs"]
mod support_database_image_generation;
#[path = "support/executor.rs"]
mod support_executor;
#[path = "support/local_storage.rs"]
mod support_local_storage;
#[path = "support/read_equivalence.rs"]
mod support_read_equivalence;
#[path = "support/storage_family_snapshot.rs"]
mod support_storage_family_snapshot;

#[path = "analytics/aggregates/aggregate_acceleration.rs"]
mod aggregate_acceleration;
#[path = "analytics/read_models/offset_substitution.rs"]
mod analytical_offset_substitution;
#[path = "analytics/projections/analytical_projection_recovery.rs"]
mod analytical_projection_recovery;
#[path = "analytics/projections/analytical_projection_schema_invalidation.rs"]
mod analytical_projection_schema_invalidation;
#[path = "analytics/projections/analytical_projections.rs"]
mod analytical_projections;
#[cfg(feature = "replay-benchmark-observation")]
#[path = "storage_indexes/storage/buffered_model_writes.rs"]
mod buffered_model_writes;
#[path = "analytics/statistics/cardinality_generation.rs"]
mod cardinality_generation;
#[path = "analytics/statistics/cardinality_incremental.rs"]
mod cardinality_incremental;
#[path = "analytics/aggregates/column_batch_encoded_aggregates.rs"]
mod column_batch_encoded_aggregates;
#[path = "analytics/column_store/column_batch_encoded_scans.rs"]
mod column_batch_encoded_scans;
#[path = "analytics/column_store/column_batch_format_v1.rs"]
mod column_batch_format_v1;
#[path = "analytics/column_store/column_batch_incremental_maintenance.rs"]
mod column_batch_incremental_maintenance;
#[path = "analytics/column_store/column_batch_resilience/mod.rs"]
mod column_batch_resilience;
#[path = "analytics/column_store/column_batches.rs"]
mod column_batches;
#[path = "storage_indexes/indexes/column_change_index_currency.rs"]
mod column_change_index_currency;
#[path = "storage_indexes/indexes/column_index_date_extremes.rs"]
mod column_index_date_extremes;
#[path = "storage_indexes/indexes/column_index_dates.rs"]
mod column_index_dates;
#[path = "storage_indexes/indexes/column_index_declared_id.rs"]
mod column_index_declared_id;
#[path = "storage_indexes/indexes/column_index_minmax.rs"]
mod column_index_minmax;
#[path = "storage_indexes/storage/column_name_reuse_resolution.rs"]
mod column_name_reuse_resolution;
#[path = "storage_indexes/column_store/mod.rs"]
mod column_store_authority;
#[path = "storage_indexes/storage/columnar_lifecycle.rs"]
mod columnar_lifecycle;
#[path = "storage_indexes/indexes/composite_scalar_index_correctness.rs"]
mod composite_scalar_index_correctness;
#[path = "columnar_surface/constraint_equivalence.rs"]
mod constraint_equivalence;
#[path = "storage_indexes/constraints/namespace_backing.rs"]
mod constraint_namespace_backing;
#[path = "storage_indexes/databases/image_generation.rs"]
mod database_image_generation;
#[path = "analytics/derived_state/derived_read_equivalence.rs"]
mod derived_read_equivalence;
#[path = "analytics/derived_state/derived_state_recovery.rs"]
mod derived_state_recovery;
#[path = "storage_indexes/indexes/evaluated_indexes/mod.rs"]
mod evaluated_indexes;
#[path = "storage_indexes/read_paths/filtered_order_read.rs"]
mod filtered_order_read;
#[path = "columnar_surface/grouped_aggregate.rs"]
mod grouped_aggregate;
#[path = "storage_indexes/storage/in_memory.rs"]
mod in_memory;
#[path = "storage_indexes/indexes/index_column_rename_restart.rs"]
mod index_column_rename_restart;
#[path = "columnar_surface/index_equivalence.rs"]
mod index_equivalence;
#[path = "storage_indexes/indexes/index_field_case.rs"]
mod index_field_case;
#[path = "storage_indexes/indexes/index_publication_recovery.rs"]
mod index_publication_recovery;
#[path = "storage_indexes/indexes/scalar_index_lexkey.rs"]
mod integration_sql_scalar_index_lexkey;
#[path = "storage_indexes/indexes/scalar_indexes/mod.rs"]
mod integration_sql_scalar_indexes;
#[path = "storage_indexes/issues/column_vector_shapes.rs"]
mod issues_column_vector_shapes;
#[path = "storage_indexes/issues/event_replay.rs"]
mod issues_event_replay;
#[path = "storage_indexes/issues/index_builds.rs"]
mod issues_index_builds;
#[path = "storage_indexes/issues/index_write_cost.rs"]
mod issues_index_write_cost;
#[path = "storage_indexes/issues/indexes.rs"]
mod issues_indexes;
#[path = "storage_indexes/issues/maintenance_batches.rs"]
mod issues_maintenance_batches;
#[path = "storage_indexes/issues/materialized_views.rs"]
mod issues_materialized_views;
#[path = "storage_indexes/issues/memory_store.rs"]
mod issues_memory_store;
#[path = "storage_indexes/issues/online_backup.rs"]
mod issues_online_backup;
#[path = "storage_indexes/issues/projections.rs"]
mod issues_projections;
#[path = "storage_indexes/issues/projections_behavior.rs"]
mod issues_projections_behavior;
#[path = "storage_indexes/issues/read_model_restarts.rs"]
mod issues_read_model_restarts;
#[path = "storage_indexes/issues/restored_indexes.rs"]
mod issues_restored_indexes;
#[path = "storage_indexes/issues/retention.rs"]
mod issues_retention;
#[path = "storage_indexes/issues/retention_behavior.rs"]
mod issues_retention_behavior;
#[path = "storage_indexes/issues/rollups.rs"]
mod issues_rollups;
#[path = "storage_indexes/issues/storage_cost.rs"]
mod issues_storage_cost;
#[path = "storage_indexes/issues/time_series.rs"]
mod issues_time_series;
#[path = "storage_indexes/issues/view_replacement.rs"]
mod issues_view_replacement;
#[path = "storage_indexes/issues/views.rs"]
mod issues_views;
#[path = "storage_indexes/key_codec/key_encoding_segment_compaction.rs"]
mod key_encoding_segment_compaction;
#[path = "storage_indexes/storage/layout_admission.rs"]
mod layout_marker_admission;
#[path = "analytics/resources/maintenance_memory_controls.rs"]
mod maintenance_memory_controls;
#[path = "analytics/projections/metadata.rs"]
mod materialized_projection_metadata;
#[path = "storage_indexes/storage/materialized_view_column_list_restart.rs"]
mod materialized_view_column_list_restart;
#[path = "storage_indexes/storage/midge_baseline_database_families.rs"]
mod midge_baseline_database_families;
#[path = "storage_indexes/storage/midge_error_paths.rs"]
mod midge_error_paths;
#[path = "storage_indexes/storage/midge_layout_bootstrap.rs"]
mod midge_layout_bootstrap;
#[path = "storage_indexes/storage/midge_legacy_migration.rs"]
mod midge_legacy_migration;
#[path = "storage_indexes/storage/midge_metadata_stats.rs"]
mod midge_metadata_stats;
#[path = "storage_indexes/storage/midge_namespace_hydration.rs"]
mod midge_namespace_hydration;
#[path = "storage_indexes/storage/midge_release_051.rs"]
mod midge_release_051;
#[path = "storage_indexes/row_codec/midge_row_blob_layout.rs"]
mod midge_row_blob_layout;
#[path = "analytics/projections/nonfinite_projection_publication.rs"]
mod nonfinite_projection_publication;
#[path = "columnar_surface/nul_row_id.rs"]
mod nul_row_id;
#[path = "storage_indexes/ownership/operational_ownership.rs"]
mod operational_ownership;
#[path = "storage_indexes/read_paths/ordered_cursor.rs"]
mod ordered_cursor;
#[path = "columnar_surface/pair.rs"]
mod pair;
#[path = "analytics/projections/projection_concurrency.rs"]
mod projection_concurrency;
#[path = "analytics/projections/projection_consistency.rs"]
mod projection_consistency;
#[path = "analytics/projections/projection_diffing.rs"]
mod projection_diffing;
#[path = "analytics/projections/projection_hash_recovery.rs"]
mod projection_hash_recovery;
#[path = "analytics/projections/projection_lifecycle/mod.rs"]
mod projection_lifecycle;
#[path = "analytics/projections/projection_repair.rs"]
mod projection_repair;
#[path = "analytics/projections/projection_verification.rs"]
mod projection_verification;
#[path = "columnar_surface/pruning_equivalence.rs"]
mod pruning_equivalence;
#[path = "columnar_surface/query_equivalence.rs"]
mod query_equivalence;
#[path = "analytics/read_models/bounded_joins.rs"]
mod read_model_bounded_join_selection;
#[path = "analytics/read_models/read_model_optimization_round/mod.rs"]
mod read_model_optimization_round;
#[path = "analytics/projections/replay_constraints.rs"]
mod replay_constraints;
#[path = "analytics/projections/replay_ledger.rs"]
mod replay_ledger;
#[path = "storage_indexes/indexes/row_blob_array_bounds.rs"]
mod row_blob_array_bounds;
#[path = "storage_indexes/indexes/scalar_index_redundant_bounds.rs"]
mod scalar_index_redundant_bounds;
#[path = "storage_indexes/read_paths/scalar_read_equivalence.rs"]
mod scalar_read_equivalence;
#[path = "analytics/column_store/dictionaries.rs"]
mod selected_dictionary_validation;
#[path = "storage_indexes/indexes/sequence_legacy_name_restart.rs"]
mod sequence_legacy_name_restart;
#[path = "storage_indexes/indexes/sequence_owner_rename_restart.rs"]
mod sequence_owner_rename_restart;
#[path = "storage_indexes/read_paths/session_input.rs"]
mod session_input;
#[path = "storage_indexes/snapshots/snapshot_restore.rs"]
mod snapshot_restore;
#[path = "storage_indexes/integrity/storage_integrity.rs"]
mod storage_integrity;
#[path = "storage_indexes/read_paths/stored_spellings.rs"]
mod stored_spellings;
#[path = "time_series_float_partitions/partitions/semantics.rs"]
mod time_series_float_partitions;
#[path = "analytics/types/arrays/typed_array_extrema.rs"]
mod typed_array_extrema;
#[path = "storage_indexes/types/temporal/instant_equality.rs"]
mod types_temporal_instant_equality;
#[path = "storage_indexes/indexes/uuid_bytea_scalar_indexes.rs"]
mod uuid_bytea_scalar_indexes;
#[path = "columnar_surface/vector_execution.rs"]
mod vector_execution;
#[path = "columnar_surface/vector_parallel.rs"]
mod vector_parallel;
#[path = "columnar_surface/vector_pruning.rs"]
mod vector_pruning;
