// pgwire: one suite per subsystem; shared fixtures stay in support/.

use cassie_test_support::support_bind_planning;
use cassie_test_support::support_bytea_input_errors;
use cassie_test_support::support_parameter_occurrence_wire;
use cassie_test_support::support_pgwire;
use cassie_test_support::support_sql;
use cassie_test_support::support_sql_fixture;
use cassie_test_support::support_sql_script;
use cassie_test_support::support_temp_dirs;
use cassie_test_support::support_type_codec_matrix;
use cassie_test_support::support_type_metadata_contract;
use cassie_test_support::support_unary_numeric;
use cassie_test_support::support_waiting_sessions;
use cassie_test_support::support_wire_sessions;

#[path = "support/boolean_aggregate_cancellation.rs"]
mod support_boolean_aggregate_cancellation;
#[path = "support/bytea_cast_planning.rs"]
mod support_bytea_cast_planning;
#[path = "support/bytea_parameter_recovery.rs"]
mod support_bytea_parameter_recovery;
#[path = "support/collection_aggregate_resources.rs"]
mod support_collection_aggregate_resources;
#[path = "support/fetch.rs"]
mod support_fetch;
#[path = "support/mixed_numeric.rs"]
mod support_mixed_numeric;
#[path = "support/pagination_unary.rs"]
mod support_pagination_unary;
#[path = "support/parameter_cache_identity.rs"]
mod support_parameter_cache_identity;
#[path = "support/parameter_operators.rs"]
mod support_parameter_operators;
#[path = "support/parameter_signature_wire.rs"]
mod support_parameter_signature_wire;
#[path = "support/pgwire_cancel_session.rs"]
mod support_pgwire_cancel_session;
#[path = "support/pgwire_transaction_boundary.rs"]
mod support_pgwire_transaction_boundary;
#[path = "support/portal_authorization.rs"]
mod support_portal_authorization;
#[path = "support/portal_memory_calibration.rs"]
mod support_portal_memory_calibration;
#[path = "support/primitive_literal_inputs.rs"]
mod support_primitive_literal_inputs;
#[path = "support/repeatable_read.rs"]
mod support_repeatable_read;
#[path = "support/scalar_presentation.rs"]
mod support_scalar_presentation;
#[path = "support/scalar_receive.rs"]
mod support_scalar_receive;
#[path = "support/skipped_conflict_returning_wire.rs"]
mod support_skipped_conflict_returning_wire;
#[path = "support/temporal_cancellation.rs"]
mod support_temporal_cancellation;
#[path = "support/tls_rotation.rs"]
mod support_tls_rotation;
#[path = "support/type_declared_null_matrix.rs"]
mod support_type_declared_null_matrix;
#[path = "support/typed_portal.rs"]
mod support_typed_portal;
#[path = "support/values_casts.rs"]
mod support_values_casts;
#[path = "support/wire_bind.rs"]
mod support_wire_bind;
#[path = "support/wire_queries.rs"]
mod support_wire_queries;

#[path = "pgwire_extended/parameters/aggregate_parameter_types.rs"]
mod aggregate_parameter_types;
#[path = "pgwire_extended/parameters/aliased_returning_parameters.rs"]
mod aliased_returning_parameters;
#[path = "pgwire_extended/mutations/ambiguous_table_names.rs"]
mod ambiguous_table_names;
#[path = "pgwire_extended/parameters/array_element_parameters.rs"]
mod array_element_parameters;
#[path = "pgwire_extended/parameters/array_uncertain_parameters.rs"]
mod array_uncertain_parameters;
#[path = "pgwire_extended/parameters/array_zone_parameters.rs"]
mod array_zone_parameters;
#[path = "pgwire_core/startup/bound_listener.rs"]
mod bound_listener;
#[path = "pgwire_extended/types/bit_bytea/cast_errors.rs"]
mod bytea_cast_errors;
#[path = "pgwire_extended/types/bit_bytea/cast_lazy_parameters.rs"]
mod bytea_cast_lazy_parameters;
#[path = "pgwire_extended/types/bit_bytea/cast_mixed.rs"]
mod bytea_cast_mixed;
#[path = "pgwire_extended/types/bit_bytea/cast_parameter_errors.rs"]
mod bytea_cast_parameter_errors;
#[path = "pgwire_extended/types/bit_bytea/cast_parameters.rs"]
mod bytea_cast_parameters;
#[path = "pgwire_extended/types/bit_bytea/cast_scopes.rs"]
mod bytea_cast_scopes;
#[path = "pgwire_extended/types/bit_bytea/decode_int2.rs"]
mod bytea_decode_int2;
#[path = "pgwire_extended/types/bit_bytea/decode_int4.rs"]
mod bytea_decode_int4;
#[path = "pgwire_extended/types/bit_bytea/decode_int8.rs"]
mod bytea_decode_int8;
#[path = "pgwire_extended/types/bit_bytea/input_allbytes.rs"]
mod bytea_input_allbytes;
#[path = "pgwire_extended/types/bit_bytea/input_cte.rs"]
mod bytea_input_cte;
#[path = "pgwire_extended/types/bit_bytea/input_errors_cte.rs"]
mod bytea_input_errors_cte;
#[path = "pgwire_extended/types/bit_bytea/input_errors_dead.rs"]
mod bytea_input_errors_dead;
#[path = "pgwire_extended/types/bit_bytea/input_errors_scalar.rs"]
mod bytea_input_errors_scalar;
#[path = "pgwire_extended/types/bit_bytea/input_errors_text.rs"]
mod bytea_input_errors_text;
#[path = "pgwire_extended/types/bit_bytea/input_literal.rs"]
mod bytea_input_literal;
#[path = "pgwire_extended/types/bit_bytea/input_parameter_errors.rs"]
mod bytea_input_parameter_errors;
#[path = "pgwire_extended/types/bit_bytea/input_parameters.rs"]
mod bytea_input_parameters;
#[path = "pgwire_extended/types/bit_bytea/input_precedence.rs"]
mod bytea_input_precedence;
#[path = "pgwire_extended/types/bit_bytea/input_text.rs"]
mod bytea_input_text;
#[path = "pgwire_extended/types/bit_bytea/casts_int2.rs"]
mod bytea_int2;
#[path = "pgwire_extended/types/bit_bytea/casts_int4.rs"]
mod bytea_int4;
#[path = "pgwire_extended/types/bit_bytea/casts_int8.rs"]
mod bytea_int8;
#[path = "pgwire_extended/parameters/calculation_parameters.rs"]
mod calculation_parameters;
#[path = "pgwire_extended/transactions/call_interruption.rs"]
mod call_interruption;
#[path = "pgwire_extended/mutations/capital_sources.rs"]
mod capital_sources;
#[path = "pgwire_extended/parameters/case_twin_outer_parameters.rs"]
mod case_twin_outer_parameters;
#[path = "pgwire_extended/parameters/case_twin_parameters.rs"]
mod case_twin_parameters;
#[path = "pgwire_extended/types/arrays/character_conditionals.rs"]
mod character_conditionals;
#[path = "pgwire_extended/types/arrays/character_logical_values.rs"]
mod character_logical_values;
#[path = "pgwire_extended/types/arrays/character_row_images.rs"]
mod character_row_images;
#[path = "pgwire_extended/types/arrays/character_using.rs"]
mod character_using;
#[path = "pgwire_extended/expressions/conditional/coalesce_promotion.rs"]
mod coalesce_promotion;
#[path = "pgwire_extended/catalogs/column_numbers.rs"]
mod column_numbers;
#[path = "pgwire_extended/parameters/column_type_parameters.rs"]
mod column_type_parameters;
#[path = "pgwire_extended/expressions/conditional/conditional_expressions.rs"]
mod conditional_expressions;
#[path = "pgwire_extended/expressions/conditional/type_diagnostics.rs"]
mod conditional_type_diagnostics;
#[path = "pgwire_extended/conflicts/update_subqueries.rs"]
mod conflict_update_subqueries;
#[path = "pgwire_extended/aggregates/constant_join_select.rs"]
mod constant_join_select;
#[path = "pgwire_extended/protocol/constant_planning.rs"]
mod constant_planning;
#[path = "pgwire_extended/catalogs/constraint_rows.rs"]
mod constraint_rows;
#[path = "pgwire_extended/copy/worker_admission.rs"]
mod copy_worker_admission;
#[path = "pgwire_extended/simple_query/create_table_as_forms.rs"]
mod create_table_as_forms;
#[path = "pgwire_extended/portals/cursor_page_statement.rs"]
mod cursor_page_statement;
#[path = "pgwire_extended/ddl/ddl_cancellation.rs"]
mod ddl_cancellation;
#[path = "pgwire_extended/mutations/declared_stars.rs"]
mod declared_stars;
#[path = "pgwire_extended/parameters/derived_parameters.rs"]
mod derived_parameters;
#[path = "pgwire_extended/ddl/detached_sequences.rs"]
mod detached_sequences;
#[path = "pgwire_extended/conflicts/excluded_types.rs"]
mod excluded_types;
#[path = "pgwire_extended/ddl/extended_ddl_forms.rs"]
mod extended_ddl_forms;
#[path = "pgwire_extended/security/grant_forms.rs"]
mod grant_forms;
#[path = "pgwire_extended/ddl/inline_references.rs"]
mod inline_references;
#[path = "pgwire/issues/binary_floats.rs"]
mod issues_binary_floats;
#[path = "pgwire/issues/busy_workers.rs"]
mod issues_busy_workers;
#[path = "pgwire/issues/client_sessions.rs"]
mod issues_client_sessions;
#[path = "pgwire/issues/client_statements.rs"]
mod issues_client_statements;
#[path = "pgwire/issues/copy.rs"]
mod issues_copy;
#[path = "pgwire/issues/copy_batches.rs"]
mod issues_copy_batches;
#[path = "pgwire/issues/copy_export.rs"]
mod issues_copy_export;
#[path = "pgwire/issues/errors.rs"]
mod issues_errors;
#[path = "pgwire/issues/parameter_coverage.rs"]
mod issues_parameter_coverage;
#[path = "pgwire/issues/parameters.rs"]
mod issues_parameters;
#[path = "pgwire/issues/protocol.rs"]
mod issues_protocol;
#[path = "pgwire/issues/protocol_behavior.rs"]
mod issues_protocol_behavior;
#[path = "pgwire/issues/server_stop.rs"]
mod issues_server_stop;
#[path = "pgwire_extended/joins/column_names.rs"]
mod join_column_names;
#[path = "pgwire_extended/joins/star_order.rs"]
mod join_star_order;
#[path = "pgwire_extended/types/json/numeric_weight_boundaries.rs"]
mod jsonb_numeric_boundaries;
#[path = "pgwire_extended/types/json/search_cycle_lineage.rs"]
mod jsonb_search_cycle_lineage;
#[path = "pgwire_extended/types/json/semantic_keys.rs"]
mod jsonb_semantic_keys;
#[path = "pgwire_extended/parameters/missing_values.rs"]
mod missing_values;
#[path = "pgwire_extended/types/numeric/mixed_numeric_comparisons.rs"]
mod mixed_numeric_comparisons;
#[path = "pgwire_extended/catalogs/name_arguments.rs"]
mod name_arguments;
#[path = "pgwire_extended/comparisons/null_safe/null_safe_predicates.rs"]
mod null_safe_predicates;
#[path = "pgwire_extended/transactions/open_writer_schema_change.rs"]
mod open_writer_schema_change;
#[path = "pgwire_extended/expressions/operand_parameter_types.rs"]
mod operand_parameter_types;
#[path = "pgwire_extended/parameters/outer_column_parameters.rs"]
mod outer_column_parameters;
#[path = "pgwire_extended/parameters/outer_id_parameters.rs"]
mod outer_id_parameters;
#[path = "pgwire_extended/parameters/parameter_admission.rs"]
mod parameter_admission;
#[path = "pgwire_extended/parameters/cache_identity.rs"]
mod parameter_cache_identity;
#[path = "pgwire_extended/parameters/cache_value_identity.rs"]
mod parameter_cache_value_identity;
#[path = "pgwire_extended/parameters/concatenation.rs"]
mod parameter_concatenation;
#[path = "pgwire_extended/parameters/operator_resolution.rs"]
mod parameter_operator_resolution;
#[path = "pgwire_extended/prepared_statements/parse_during_index_build.rs"]
mod parse_during_index_build;
#[path = "pgwire_core/protocol/pgwire.rs"]
mod pgwire;
#[path = "pgwire_extended/protocol/aliases.rs"]
mod pgwire_aliases;
#[path = "pgwire_core/codecs/binary/binary_codecs/mod.rs"]
mod pgwire_binary_codecs;
#[path = "pgwire_extended/protocol/boolean_binary.rs"]
mod pgwire_boolean_binary;
#[path = "pgwire_extended/protocol/boolean_contexts.rs"]
mod pgwire_boolean_contexts;
#[path = "pgwire_extended/parameters/boolean_parameter_families.rs"]
mod pgwire_boolean_parameter_families;
#[path = "pgwire_core/cancellation/semantics.rs"]
mod pgwire_cancellation;
#[path = "pgwire_extended/types/arrays/character_casts.rs"]
mod pgwire_character_array_casts;
#[path = "pgwire_core/copy/copy_protocol.rs"]
mod pgwire_copy_protocol;
#[path = "pgwire_core/copy/copy_recovery.rs"]
mod pgwire_copy_recovery;
#[path = "pgwire_extended/copy/replayable_transactions.rs"]
mod pgwire_copy_replayable_transactions;
#[path = "pgwire_core/databases/database_images.rs"]
mod pgwire_database_images;
#[path = "pgwire_core/databases/database_scope.rs"]
mod pgwire_database_scope;
#[path = "pgwire_extended/empty_query/semantics.rs"]
mod pgwire_empty_query;
#[path = "pgwire_extended/protocol/control.rs"]
mod pgwire_extended_control;
#[path = "pgwire_extended/protocol/execution.rs"]
mod pgwire_extended_execution;
#[path = "pgwire_extended/protocol/lifecycle.rs"]
mod pgwire_extended_lifecycle;
#[path = "pgwire_extended/descriptors/metadata.rs"]
mod pgwire_extended_metadata;
#[path = "pgwire_extended/mod.rs"]
mod pgwire_extended_pgwire_extended;
#[path = "pgwire_extended/prepared_statements/prepared.rs"]
mod pgwire_extended_prepared;
#[path = "pgwire_core/protocol/framing.rs"]
mod pgwire_framing;
#[path = "pgwire_core/protocol/hardening.rs"]
mod pgwire_hardening;
#[path = "pgwire_core/transactions/idle_timeouts.rs"]
mod pgwire_idle_timeouts;
#[path = "pgwire_extended/portals/materialized_portal.rs"]
mod pgwire_materialized_portal;
#[path = "pgwire_extended/ctes/materialized_projection_metadata.rs"]
mod pgwire_materialized_projection_metadata;
#[path = "pgwire_core/metrics/semantics.rs"]
mod pgwire_metrics;
#[path = "pgwire_extended/types/native_name.rs"]
mod pgwire_native_name;
#[path = "pgwire_extended/protocol/pagination.rs"]
mod pgwire_pagination;
#[path = "pgwire_extended/parameters/occurrences.rs"]
mod pgwire_parameter_occurrences;
#[path = "pgwire_extended/parameters/parameter_signatures.rs"]
mod pgwire_parameter_signatures;
#[path = "pgwire_extended/parameters/parameter_slot_completeness.rs"]
mod pgwire_parameter_slot_completeness;
#[path = "pgwire_extended/portals/portal_completion.rs"]
mod pgwire_portal_completion;
#[path = "pgwire_extended/portals/portal_lifecycle_boundaries.rs"]
mod pgwire_portal_lifecycle_boundaries;
#[path = "pgwire_extended/portals/portal_safety.rs"]
mod pgwire_portal_safety;
#[path = "pgwire_extended/portals/portal_streaming.rs"]
mod pgwire_portal_streaming;
#[path = "pgwire_extended/portals/portal_wire_sequences.rs"]
mod pgwire_portal_wire_sequences;
#[path = "pgwire_extended/simple_query/report_semantics.rs"]
mod pgwire_report_semantics;
#[path = "pgwire_extended/results/result_framing.rs"]
mod pgwire_result_framing;
#[path = "pgwire_extended/simple_query/routine_drop_reports.rs"]
mod pgwire_routine_drop_reports;
#[path = "pgwire_extended/portals/row_limited_portal.rs"]
mod pgwire_row_limited_portal;
#[path = "pgwire_extended/protocol/scalar_receive_errors.rs"]
mod pgwire_scalar_receive_errors;
#[path = "pgwire_core/simple_query/semantics/mod.rs"]
mod pgwire_simple_query;
#[path = "pgwire_extended/simple_query/simple_query_batch.rs"]
mod pgwire_simple_query_batch;
#[path = "pgwire_core/startup/semantics.rs"]
mod pgwire_startup;
#[path = "pgwire_core/protocol/statement_lifecycle.rs"]
mod pgwire_statement_lifecycle;
#[path = "pgwire_core/parameters/text_parameters.rs"]
mod pgwire_text_parameters;
#[path = "pgwire_core/tls/semantics.rs"]
mod pgwire_tls;
#[path = "pgwire_extended/transactions/transaction_boundaries.rs"]
mod pgwire_transaction_boundaries;
#[path = "pgwire_extended/transactions/transaction_portal_handoffs.rs"]
mod pgwire_transaction_portal_handoffs;
#[path = "pgwire_core/transactions/transaction_semantics.rs"]
mod pgwire_transaction_semantics;
#[path = "pgwire_core/transactions/transaction_staging.rs"]
mod pgwire_transaction_staging;
#[path = "pgwire_extended/types/arrays/aggregate_identity/semantics.rs"]
mod pgwire_type_array_text_inputs;
#[path = "pgwire_extended/types/character/bpchar_casts.rs"]
mod pgwire_type_bpchar_casts;
#[path = "pgwire_extended/type_resolution/codec_boundaries.rs"]
mod pgwire_type_codec_boundaries;
#[path = "pgwire_extended/type_resolution/declared_null_matrix.rs"]
mod pgwire_type_declared_null_matrix;
#[path = "pgwire_extended/types/real/float_precision.rs"]
mod pgwire_type_float_precision;
#[path = "pgwire_extended/types/json/json_array_nulls.rs"]
mod pgwire_type_json_array_nulls;
#[path = "pgwire_extended/types/json/constructors/errors.rs"]
mod pgwire_type_json_scalar_documents;
#[path = "pgwire_extended/aggregates/numeric/numeric_metadata.rs"]
mod pgwire_type_numeric_metadata;
#[path = "pgwire_extended/type_resolution/output_identifier_identity.rs"]
mod pgwire_type_output_identifier_identity;
#[path = "pgwire_extended/type_resolution/output_source_columns.rs"]
mod pgwire_type_output_source_columns;
#[path = "pgwire_extended/type_resolution/output_source_seams.rs"]
mod pgwire_type_output_source_seams;
#[path = "pgwire_extended/types/real/real_wire.rs"]
mod pgwire_type_real_wire;
#[path = "pgwire_extended/types/scalars/scalar_array_matrix.rs"]
mod pgwire_type_scalar_array_matrix;
#[path = "pgwire_extended/types/scalars/scalar_matrix.rs"]
mod pgwire_type_scalar_matrix;
#[path = "pgwire_extended/type_resolution/unknown_metadata.rs"]
mod pgwire_type_unknown_metadata;
#[path = "pgwire_extended/types/arrays/vector_array_metadata.rs"]
mod pgwire_type_vector_array_metadata;
#[path = "pgwire_extended/protocol/vector_carriers.rs"]
mod pgwire_type_vector_carriers;
#[path = "pgwire_extended/portals/typed_portal.rs"]
mod pgwire_typed_portal;
#[path = "pgwire_extended/types_suite.rs"]
mod pgwire_types_pgwire_extended;
#[path = "pgwire_extended/parameters/unsigned_parameter_oids.rs"]
mod pgwire_unsigned_parameter_oids;
#[path = "pgwire_extended/parameters/upsert_destination.rs"]
mod pgwire_upsert_destination;
#[path = "pgwire_extended/transactions/plan_reuse.rs"]
mod plan_reuse;
#[path = "pgwire_extended/security/portal_authorization.rs"]
mod portal_authorization;
#[path = "pgwire_extended/portals/portal_memory_calibration.rs"]
mod portal_memory_calibration;
#[path = "pgwire_extended/security/prepare_privileges.rs"]
mod prepare_privileges;
#[path = "pgwire_extended/mutations/joined_unknown_columns.rs"]
mod prepared_joined_unknown_columns;
#[path = "pgwire_extended/simple_query/procedure_error_codes.rs"]
mod procedure_error_codes;
#[path = "pgwire_extended/descriptors/projection_command_families.rs"]
mod projection_command_families_describe;
#[path = "pgwire_extended/descriptors/projection_verification.rs"]
mod projection_verification_describe;
#[path = "pgwire_extended/transactions/projector_visibility.rs"]
mod projector_visibility;
#[path = "pgwire_extended/catalogs/psql_list_commands.rs"]
mod psql_list_commands;
#[path = "pgwire_extended/mutations/qualified_quoted_tables.rs"]
mod qualified_quoted_tables;
#[path = "pgwire_extended/security/quoted_grant_targets.rs"]
mod quoted_grant_targets;
#[path = "pgwire_extended/ddl/quoted_schema_names.rs"]
mod quoted_schema_names;
#[path = "pgwire_extended/mutations/quoted_source_aliases.rs"]
mod quoted_source_aliases;
#[path = "pgwire_extended/transactions/repeatable_cancellation.rs"]
mod repeatable_cancellation;
#[path = "pgwire_extended/transactions/repeatable_catalog_drops.rs"]
mod repeatable_catalog_drops;
#[path = "pgwire_extended/transactions/repeatable_own_views.rs"]
mod repeatable_own_views;
#[path = "pgwire_extended/transactions/repeatable_read.rs"]
mod repeatable_read;
#[path = "pgwire_extended/transactions/replayable_mode_reuse.rs"]
mod replayable_mode_reuse;
#[path = "pgwire_extended/mutations/returning_whole_rows.rs"]
mod returning_whole_rows;
#[path = "pgwire_extended/types/review_diagnostics.rs"]
mod review_diagnostics;
#[path = "pgwire_extended/security/role_names.rs"]
mod role_names;
#[path = "pgwire_extended/mutations/row_image_types.rs"]
mod row_image_types;
#[path = "pgwire_extended/transactions/row_wait_copy_retention.rs"]
mod row_wait_copy_retention;
#[path = "pgwire_extended/transactions/row_wait_roles.rs"]
mod row_wait_roles;
#[path = "pgwire_extended/transactions/row_wait_schema_changes.rs"]
mod row_wait_schema_changes;
#[path = "pgwire_extended/transactions/row_wait_subqueries.rs"]
mod row_wait_subqueries;
#[path = "pgwire_extended/transactions/row_wait_workers.rs"]
mod row_wait_workers;
#[path = "pgwire_core/codecs/scalar_casts.rs"]
mod scalar_casts;
#[path = "pgwire_extended/parameters/scalar_index_bounds.rs"]
mod scalar_index_bounds;
#[path = "pgwire_extended/parameters/schema_qualified_parameters.rs"]
mod schema_qualified_parameters;
#[path = "pgwire_extended/mutations/schema_references.rs"]
mod schema_references;
#[path = "pgwire_extended/mutations/schema_twin_sources.rs"]
mod schema_twin_sources;
#[path = "pgwire_extended/results/search_result_types.rs"]
mod search_result_types;
#[path = "pgwire_extended/simple_query/sequence_relations.rs"]
mod sequence_relations;
#[path = "pgwire_core/startup/server_shutdown.rs"]
mod server_shutdown;
#[path = "pgwire_extended/parameters/set_operation_names.rs"]
mod set_operation_name_parameters;
#[path = "pgwire_extended/protocol/set_quantifiers.rs"]
mod set_quantifiers;
#[path = "pgwire_extended/security/short_insert_privileges.rs"]
mod short_insert_privileges;
#[path = "pgwire_extended/single_worker.rs"]
mod single_worker;
#[path = "pgwire_extended/conflicts/skipped_conflict_returning.rs"]
mod skipped_conflict_returning;
#[path = "pgwire_extended/mutations/source_whole_rows.rs"]
mod source_whole_rows;
#[path = "pgwire_core/startup/negotiation.rs"]
mod startup_negotiation;
#[path = "pgwire_core/startup/protocol_3_2.rs"]
mod startup_protocol_3_2;
#[path = "pgwire_extended/protocol/statement_visibility.rs"]
mod statement_visibility;
#[path = "pgwire_extended/aggregates/windows/statistical_filter.rs"]
mod statistical_filter_windows;
#[path = "pgwire_extended/transactions/table_result_versions.rs"]
mod table_result_versions;
#[path = "pgwire_extended/transactions/transaction_errors.rs"]
mod transaction_errors;
#[path = "pgwire_extended/transactions/transaction_owned_sequences.rs"]
mod transaction_owned_sequences;
#[path = "pgwire_extended/mutations/unaliased_sources.rs"]
mod unaliased_sources;
#[path = "pgwire_extended/conflicts/unique_validation_errors.rs"]
mod unique_validation_errors;
#[path = "pgwire_extended/mutations/untyped_null_sources.rs"]
mod untyped_null_sources;
#[path = "pgwire_extended/ddl/using_names.rs"]
mod using_names;
#[path = "pgwire_extended/parameters/utility_values.rs"]
mod utility_values;
#[path = "pgwire_extended/joins/versioned_payload.rs"]
mod versioned_payload;
#[path = "pgwire_extended/aggregates/windows/window_expressions.rs"]
mod window_expressions;
#[path = "pgwire_extended/transactions/wire_result_cache.rs"]
mod wire_result_cache;
#[path = "pgwire_extended/parameters/with_query_parameters.rs"]
mod with_query_parameters;
#[path = "pgwire_extended/security/with_query_privileges.rs"]
mod with_query_privileges;
#[path = "pgwire_extended/mutations/write_full_names.rs"]
mod write_full_names;
#[path = "pgwire_extended/parameters/write_parameters.rs"]
mod write_parameters;
#[path = "pgwire_extended/mutations/write_table_functions.rs"]
mod write_table_functions;
#[path = "pgwire_extended/parameters/writing_query_parameters.rs"]
mod writing_query_parameters;
