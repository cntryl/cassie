// pgwire_types: subsystem-owned wire contracts; shared fixtures stay in support/.

#[path = "pgwire_extended/types/numeric/mixed_numeric_comparisons.rs"]
mod mixed_numeric_comparisons;

#[path = "pgwire_extended/types/native_name.rs"]
mod pgwire_native_name;

#[path = "pgwire_extended/types/json/json_array_nulls.rs"]
mod pgwire_type_json_array_nulls;

#[path = "pgwire_extended/types/json/constructors/errors.rs"]
mod pgwire_type_json_scalar_documents;

#[path = "pgwire_extended/type_resolution/unknown_metadata.rs"]
mod pgwire_type_unknown_metadata;

#[path = "pgwire_extended/types/arrays/vector_array_metadata.rs"]
mod pgwire_type_vector_array_metadata;

#[path = "pgwire_extended/types/scalars/scalar_array_matrix.rs"]
mod pgwire_type_scalar_array_matrix;

#[path = "pgwire_extended/types/scalars/scalar_matrix.rs"]
mod pgwire_type_scalar_matrix;

#[path = "pgwire_extended/types/arrays/character_conditionals.rs"]
mod character_conditionals;

#[path = "pgwire_extended/types/arrays/character_logical_values.rs"]
mod character_logical_values;

#[path = "pgwire_extended/types/arrays/character_row_images.rs"]
mod character_row_images;

#[path = "pgwire_extended/types/arrays/character_using.rs"]
mod character_using;

#[path = "pgwire_extended/types/arrays/character_casts.rs"]
mod pgwire_character_array_casts;

#[path = "pgwire_extended/types/arrays/aggregate_identity/semantics.rs"]
mod pgwire_type_array_text_inputs;

#[path = "pgwire_extended/type_resolution/codec_boundaries.rs"]
mod pgwire_type_codec_boundaries;

#[path = "pgwire_extended/type_resolution/declared_null_matrix.rs"]
mod pgwire_type_declared_null_matrix;

#[path = "pgwire_extended/types/character/bpchar_casts.rs"]
mod pgwire_type_bpchar_casts;

#[path = "pgwire_extended/types/real/float_precision.rs"]
mod pgwire_type_float_precision;

#[path = "pgwire_extended/type_resolution/output_source_columns.rs"]
mod pgwire_type_output_source_columns;

#[path = "pgwire_extended/type_resolution/output_source_seams.rs"]
mod pgwire_type_output_source_seams;

#[path = "pgwire_extended/types/real/real_wire.rs"]
mod pgwire_type_real_wire;

#[path = "pgwire_extended/type_resolution/output_identifier_identity.rs"]
mod pgwire_type_output_identifier_identity;

#[path = "pgwire_extended/types/bit_bytea/casts_int2.rs"]
mod bytea_int2;

#[path = "pgwire_extended/types/bit_bytea/casts_int4.rs"]
mod bytea_int4;

#[path = "pgwire_extended/types/bit_bytea/casts_int8.rs"]
mod bytea_int8;

#[path = "pgwire_extended/types/bit_bytea/decode_int2.rs"]
mod bytea_decode_int2;

#[path = "pgwire_extended/types/bit_bytea/decode_int4.rs"]
mod bytea_decode_int4;

#[path = "pgwire_extended/types/bit_bytea/decode_int8.rs"]
mod bytea_decode_int8;

#[path = "pgwire_extended/types/bit_bytea/cast_errors.rs"]
mod bytea_cast_errors;

#[path = "pgwire_extended/types/bit_bytea/cast_parameters.rs"]
mod bytea_cast_parameters;

#[path = "pgwire_extended/types/bit_bytea/cast_mixed.rs"]
mod bytea_cast_mixed;

#[path = "pgwire_extended/types/bit_bytea/cast_parameter_errors.rs"]
mod bytea_cast_parameter_errors;

#[path = "pgwire_extended/types/bit_bytea/cast_scopes.rs"]
mod bytea_cast_scopes;

#[path = "pgwire_extended/types/bit_bytea/cast_lazy_parameters.rs"]
mod bytea_cast_lazy_parameters;

#[path = "pgwire_extended/types/bit_bytea/input_literal.rs"]
mod bytea_input_literal;

#[path = "pgwire_extended/types/bit_bytea/input_text.rs"]
mod bytea_input_text;

#[path = "pgwire_extended/types/bit_bytea/input_cte.rs"]
mod bytea_input_cte;

#[path = "pgwire_extended/types/bit_bytea/input_errors_scalar.rs"]
mod bytea_input_errors_scalar;

#[path = "pgwire_extended/types/bit_bytea/input_errors_dead.rs"]
mod bytea_input_errors_dead;

#[path = "pgwire_extended/types/bit_bytea/input_errors_cte.rs"]
mod bytea_input_errors_cte;

#[path = "pgwire_extended/types/bit_bytea/input_errors_text.rs"]
mod bytea_input_errors_text;

#[path = "pgwire_extended/types/bit_bytea/input_parameter_errors.rs"]
mod bytea_input_parameter_errors;

#[path = "pgwire_extended/types/bit_bytea/input_parameters.rs"]
mod bytea_input_parameters;

#[path = "pgwire_extended/types/bit_bytea/input_precedence.rs"]
mod bytea_input_precedence;

#[path = "pgwire_extended/types/bit_bytea/input_allbytes.rs"]
mod bytea_input_allbytes;

#[path = "pgwire_extended/types/review_diagnostics.rs"]
mod review_diagnostics;

#[path = "pgwire_extended/types/json/semantic_keys.rs"]
mod jsonb_semantic_keys;

#[path = "pgwire_extended/types/json/numeric_weight_boundaries.rs"]
mod jsonb_numeric_boundaries;

#[path = "pgwire_extended/types/json/search_cycle_lineage.rs"]
mod jsonb_search_cycle_lineage;

use cassie_test_support::support_bind_planning;

#[path = "support/bytea_cast_planning.rs"]
mod support_bytea_cast_planning;

use cassie_test_support::support_bytea_input_errors;

#[path = "support/bytea_parameter_recovery.rs"]
mod support_bytea_parameter_recovery;

#[path = "support/mixed_numeric.rs"]
mod support_mixed_numeric;

use cassie_test_support::support_parameter_occurrence_wire;

use cassie_test_support::support_pgwire;

use cassie_test_support::support_sql;

#[path = "support/temporal_cancellation.rs"]
mod support_temporal_cancellation;

use cassie_test_support::support_type_codec_matrix;

#[path = "support/type_declared_null_matrix.rs"]
mod support_type_declared_null_matrix;

use cassie_test_support::support_type_metadata_contract;

use cassie_test_support::support_wire_sessions;

use cassie_test_support::support_waiting_sessions;

use cassie_test_support::support_sql_fixture;

#[path = "support/values_casts.rs"]
mod support_values_casts;

#[path = "pgwire_extended/types_suite.rs"]
mod pgwire_extended;

#[path = "support/sql_script.rs"]
mod support_sql_script;

#[path = "issue_regressions/mod.rs"]
mod issue_regressions;

#[path = "issue_behavior/after_truncate.rs"]
mod issue_behavior_after_truncate;
#[path = "issue_behavior/busy_workers.rs"]
mod issue_behavior_busy_workers;

#[path = "issue_behavior/canceled_commit.rs"]
mod issue_behavior_canceled_commit;
#[path = "issue_behavior/dropped_function.rs"]
mod issue_behavior_dropped_function;

#[path = "issue_behavior/event_replay.rs"]
mod issue_behavior_event_replay;

#[path = "issue_behavior/index_builds.rs"]
mod issue_behavior_index_builds;

#[path = "issue_behavior/memory_store.rs"]
mod issue_behavior_memory_store;

#[path = "issue_behavior/old_array_values.rs"]
mod issue_behavior_old_array_values;

#[path = "issue_behavior/projections.rs"]
mod issue_behavior_projections;

#[path = "issue_behavior/protocol.rs"]
mod issue_behavior_protocol;

#[path = "issue_behavior/rest.rs"]
mod issue_behavior_rest;

#[path = "issue_behavior/restored_indexes.rs"]
mod issue_behavior_restored_indexes;

#[path = "issue_behavior/retention.rs"]
mod issue_behavior_retention;

#[path = "issue_behavior/row_waits.rs"]
mod issue_behavior_row_waits;

#[path = "issue_behavior/running_totals.rs"]
mod issue_behavior_running_totals;

#[path = "issue_behavior/server_stop.rs"]
mod issue_behavior_server_stop;

#[path = "issue_behavior/unrelated_reads.rs"]
mod issue_behavior_unrelated_reads;

#[path = "issue_behavior/upsert_race.rs"]
mod issue_behavior_upsert_race;

#[path = "issue_behavior/vector_clusters.rs"]
mod issue_behavior_vector_clusters;
#[path = "issue_behavior/vector_reach.rs"]
mod issue_behavior_vector_reach;
#[path = "issue_behavior/vector_rebuild.rs"]
mod issue_behavior_vector_rebuild;

#[path = "issue_behavior/activity_views.rs"]
mod issue_behavior_activity_views;

#[path = "issue_behavior/advisory_locks.rs"]
mod issue_behavior_advisory_locks;

#[path = "issue_behavior/binary_floats.rs"]
mod issue_behavior_binary_floats;

#[path = "issue_behavior/bounded_reads.rs"]
mod issue_behavior_bounded_reads;

#[path = "issue_behavior/bounded_work.rs"]
mod issue_behavior_bounded_work;

#[path = "issue_behavior/client_sessions.rs"]
mod issue_behavior_client_sessions;

#[path = "issue_behavior/column_vector_shapes.rs"]
mod issue_behavior_column_vector_shapes;

#[path = "issue_behavior/copy_batches.rs"]
mod issue_behavior_copy_batches;

#[path = "issue_behavior/copy_export.rs"]
mod issue_behavior_copy_export;

#[path = "issue_behavior/dml_reads.rs"]
mod issue_behavior_dml_reads;

#[path = "issue_behavior/documentation_claims.rs"]
mod issue_behavior_documentation_claims;

#[path = "issue_behavior/embedding_batches.rs"]
mod issue_behavior_embedding_batches;

#[path = "issue_behavior/index_write_cost.rs"]
mod issue_behavior_index_write_cost;

#[path = "issue_behavior/json_storage.rs"]
mod issue_behavior_json_storage;

#[path = "issue_behavior/maintenance_batches.rs"]
mod issue_behavior_maintenance_batches;

#[path = "issue_behavior/name_restarts.rs"]
mod issue_behavior_name_restarts;

#[path = "issue_behavior/online_backup.rs"]
mod issue_behavior_online_backup;

#[path = "issue_behavior/parameter_coverage.rs"]
mod issue_behavior_parameter_coverage;

#[path = "issue_behavior/psql_commands.rs"]
mod issue_behavior_psql_commands;

#[path = "issue_behavior/read_model_restarts.rs"]
mod issue_behavior_read_model_restarts;

#[path = "issue_behavior/rest_delete_waits.rs"]
mod issue_behavior_rest_delete_waits;

#[path = "issue_behavior/schema_change_work.rs"]
mod issue_behavior_schema_change_work;

#[path = "issue_behavior/sequence_blocks.rs"]
mod issue_behavior_sequence_blocks;

#[path = "issue_behavior/storage_cost.rs"]
mod issue_behavior_storage_cost;

#[path = "issue_behavior/stored_constraints.rs"]
mod issue_behavior_stored_constraints;

#[path = "issue_behavior/stored_values_restart.rs"]
mod issue_behavior_stored_values_restart;

#[path = "issue_behavior/table_swaps.rs"]
mod issue_behavior_table_swaps;

#[path = "issue_behavior/type_changes.rs"]
mod issue_behavior_type_changes;

#[path = "issue_behavior/typed_defaults.rs"]
mod issue_behavior_typed_defaults;

#[path = "issue_behavior/write_checks.rs"]
mod issue_behavior_write_checks;

#[path = "issue_behavior/write_concurrency.rs"]
mod issue_behavior_write_concurrency;

#[path = "issue_behavior/read_memory.rs"]
mod issue_behavior_read_memory;

#[path = "issue_behavior/read_model_paths.rs"]
mod issue_behavior_read_model_paths;

#[path = "issue_behavior/scan_work.rs"]
mod issue_behavior_scan_work;

#[path = "issue_behavior/read_answers.rs"]
mod issue_behavior_read_answers;
