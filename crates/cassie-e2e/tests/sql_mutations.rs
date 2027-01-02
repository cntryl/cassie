// sql_mutations: one suite per subsystem; shared fixtures stay in support/.

use cassie_test_support::support_pgwire;
use cassie_test_support::support_sql;
use cassie_test_support::support_sql_fixture;
use cassie_test_support::support_sql_script;
use cassie_test_support::support_temp_dirs;
use cassie_test_support::support_waiting_sessions;
use cassie_test_support::support_wire_sessions;

#[path = "support/catalog_directory.rs"]
mod support_catalog_directory;
#[path = "support/constraint_ingress.rs"]
mod support_constraint_ingress;
#[path = "support/data_dir.rs"]
mod support_data_dir;
#[path = "support/local_storage.rs"]
mod support_local_storage;
#[path = "support/mixed_numeric_dml.rs"]
mod support_mixed_numeric_dml;
#[path = "support/scalar_index_rebuild.rs"]
mod support_scalar_index_rebuild;

#[path = "sql_mutations/constraints/unique/added_column_index.rs"]
mod added_column_index;
#[path = "sql_mutations/ddl/added_sequence_columns.rs"]
mod added_sequence_columns;
#[path = "sql_mutations/dml/aliased_returning_writes.rs"]
mod aliased_returning_writes;
#[path = "sql_mutations/constraints/alter_add_column_constraints.rs"]
mod alter_add_column_constraints;
#[path = "sql_mutations/constraints/alter_add_column_default_violations.rs"]
mod alter_add_column_default_violations;
#[path = "sql_mutations/ddl/alter_column_declared_case.rs"]
mod alter_column_declared_case;
#[path = "sql_mutations/ddl/alter_table_bare_column.rs"]
mod alter_table_bare_column;
#[path = "sql_mutations/types/arrays/array_bound_limits.rs"]
mod array_bound_limits;
#[path = "sql_mutations/mutations/bulk_memory.rs"]
mod bulk_memory;
#[path = "sql_mutations/ddl/call_argument_expressions.rs"]
mod call_argument_expressions;
#[path = "sql_mutations/constraints/foreign_keys/cascaded_matches.rs"]
mod cascaded_matches;
#[path = "sql_mutations/dml/case_twin_outer_writes.rs"]
mod case_twin_outer_writes;
#[path = "sql_mutations/constraints/unique/char_unique_trailing_blanks.rs"]
mod char_unique_trailing_blanks;
#[path = "sql_mutations/constraints/check_literal_rejections.rs"]
mod check_literal_rejections;
#[path = "sql_mutations/constraints/check_literal_types.rs"]
mod check_literal_types;
#[path = "sql_mutations/ddl/column_case_twins.rs"]
mod column_case_twins;
#[path = "sql_mutations/ddl/column_type_default_values.rs"]
mod column_type_default_values;
#[path = "sql_mutations/ddl/column_type_defaults.rs"]
mod column_type_defaults;
#[path = "sql_mutations/ddl/column_type_rules.rs"]
mod column_type_rules;
#[path = "sql_mutations/ddl/column_type_without_using.rs"]
mod column_type_without_using;
#[path = "sql_mutations/constraints/unique/composite_unique_constraints.rs"]
mod composite_unique_constraints;
#[path = "constraint_ingress/suite.rs"]
mod constraint_ingress;
#[path = "sql_mutations/constraints/constraint_name_case.rs"]
mod constraint_name_case;
#[path = "sql_mutations/constraints/constraint_names.rs"]
mod constraint_names;
#[path = "sql_mutations/copy/copy_array_text_input.rs"]
mod copy_array_text_input;
#[path = "sql_mutations/copy/copy_csv_null_fields.rs"]
mod copy_csv_null_fields;
#[path = "sql_mutations/copy/copy_empty_row_id.rs"]
mod copy_empty_row_id;
#[path = "sql_mutations/copy/copy_transaction_boundaries.rs"]
mod copy_transaction_boundaries;
#[path = "sql_mutations/ddl/covered_column_drops.rs"]
mod covered_column_drops;
#[path = "sql_mutations/transactions/ddl_beside_writes.rs"]
mod ddl_beside_writes;
#[path = "sql_mutations/ddl/declared_columns.rs"]
mod declared_columns;
#[path = "sql_mutations/dml/declared_star_assignments.rs"]
mod declared_star_assignments;
#[path = "sql_mutations/transactions/definitions_beside_writes.rs"]
mod definitions_beside_writes;
#[path = "sql_mutations/atomicity/dml_statement_atomicity.rs"]
mod dml_statement_atomicity;
#[path = "sql_mutations/sequences/drop_column_owned_sequence.rs"]
mod drop_column_owned_sequence;
#[path = "sql_mutations/ddl/drop_column_rules.rs"]
mod drop_column_rules;
#[path = "sql_mutations/ddl/drop_view_options.rs"]
mod drop_view_options;
#[path = "sql_mutations/constraints/unique/equal_key_spellings.rs"]
mod equal_key_spellings;
#[path = "sql_mutations/conflicts/excluded_types.rs"]
mod excluded_types;
#[path = "expression_index_upsert/suite.rs"]
mod expression_index_upsert;
#[path = "sql_mutations/ddl/failed_index_publication.rs"]
mod failed_index_publication;
#[path = "sql_mutations/constraints/foreign_keys/foreign_key_concurrency.rs"]
mod foreign_key_concurrency;
#[path = "sql_mutations/constraints/foreign_keys/foreign_key_ddl_lifecycle.rs"]
mod foreign_key_ddl_lifecycle;
#[path = "sql_mutations/constraints/foreign_keys/foreign_key_integrity.rs"]
mod foreign_key_integrity;
#[path = "sql_mutations/constraints/foreign_keys/multiple_keys.rs"]
mod foreign_key_multiple_keys;
#[path = "sql_mutations/ddl/graph_column_names.rs"]
mod graph_column_names;
#[path = "sql_mutations/constraints/foreign_keys/incomparable_types.rs"]
mod incomparable_key_types;
#[path = "sql_mutations/ddl/index_column_names.rs"]
mod index_column_names;
#[path = "sql_mutations/ddl/index_namespace.rs"]
mod index_namespace;
#[path = "sql_mutations/ddl/indexed_table_swaps.rs"]
mod indexed_table_swaps;
#[path = "sql_mutations/insert/declared_returning.rs"]
mod insert_declared_returning;
#[path = "sql_mutations/insert/declared_stars.rs"]
mod insert_declared_stars;
#[path = "sql_mutations/insert/default_cells.rs"]
mod insert_default_cells;
#[path = "sql_mutations/insert/integer_range.rs"]
mod insert_integer_range;
#[path = "sql_mutations/insert/query_sources.rs"]
mod insert_query_sources;
#[path = "sql_mutations/insert/short_values.rs"]
mod insert_short_values;
#[path = "sql_mutations/insert/stored_subqueries.rs"]
mod insert_stored_subqueries;
#[path = "sql_mutations/insert/unknown_literals.rs"]
mod insert_unknown_literals;
#[path = "sql_mutations/constraints/semantics/mod.rs"]
mod integration_sql_constraints;
#[path = "sql_mutations/delete/semantics.rs"]
mod integration_sql_delete;
#[path = "sql_mutations/constraints/drop_constraint.rs"]
mod integration_sql_drop_constraint;
#[path = "sql_mutations/constraints/foreign_keys/semantics.rs"]
mod integration_sql_foreign_keys;
#[path = "sql_mutations/ddl/idempotent_ddl.rs"]
mod integration_sql_idempotent_ddl;
#[path = "sql_mutations/insert/insert_select.rs"]
mod integration_sql_insert_select;
#[path = "sql_mutations/insert/insert_values.rs"]
mod integration_sql_insert_values;
#[path = "sql_mutations/transactions/transaction_storage_failures.rs"]
mod integration_sql_transaction_storage_failures;
#[path = "sql_mutations/transactions/transaction_visibility.rs"]
mod integration_sql_transaction_visibility;
#[path = "sql_mutations/transactions/semantics/mod.rs"]
mod integration_sql_transactions;
#[path = "sql_mutations/update/semantics.rs"]
mod integration_sql_update;
#[path = "sql_mutations/conflicts/upsert.rs"]
mod integration_sql_upsert;
#[path = "sql_mutations/conflicts/upsert_concurrency.rs"]
mod integration_sql_upsert_concurrency;
#[path = "sql_mutations/conflicts/upsert_row_claims.rs"]
mod integration_sql_upsert_row_claims;
#[path = "sql_mutations/ddl/interrupted_index_build.rs"]
mod interrupted_index_build;
#[path = "sql_mutations/ddl/interrupted_unique_constraint.rs"]
mod interrupted_unique_constraint;
#[path = "sql_mutations/issues/advisory_locks.rs"]
mod issues_advisory_locks;
#[path = "sql_mutations/issues/after_truncate.rs"]
mod issues_after_truncate;
#[path = "sql_mutations/issues/alter_table.rs"]
mod issues_alter_table;
#[path = "sql_mutations/issues/alter_type.rs"]
mod issues_alter_type;
#[path = "sql_mutations/issues/canceled_commit.rs"]
mod issues_canceled_commit;
#[path = "sql_mutations/issues/check_expressions.rs"]
mod issues_check_expressions;
#[path = "sql_mutations/issues/checks.rs"]
mod issues_checks;
#[path = "sql_mutations/issues/constraint_error_fields.rs"]
mod issues_constraint_error_fields;
#[path = "sql_mutations/issues/constraint_names.rs"]
mod issues_constraint_names;
#[path = "sql_mutations/issues/create_table_as.rs"]
mod issues_create_table_as;
#[path = "sql_mutations/issues/dml_reads.rs"]
mod issues_dml_reads;
#[path = "sql_mutations/issues/drop_column.rs"]
mod issues_drop_column;
#[path = "sql_mutations/issues/dropped_function.rs"]
mod issues_dropped_function;
#[path = "sql_mutations/issues/foreign_key_forms.rs"]
mod issues_foreign_key_forms;
#[path = "sql_mutations/issues/foreign_keys.rs"]
mod issues_foreign_keys;
#[path = "sql_mutations/issues/generated_columns.rs"]
mod issues_generated_columns;
#[path = "sql_mutations/issues/merge.rs"]
mod issues_merge;
#[path = "sql_mutations/issues/rest_delete_waits.rs"]
mod issues_rest_delete_waits;
#[path = "sql_mutations/issues/returning.rs"]
mod issues_returning;
#[path = "sql_mutations/issues/routines.rs"]
mod issues_routines;
#[path = "sql_mutations/issues/row_waits.rs"]
mod issues_row_waits;
#[path = "sql_mutations/issues/row_waits_behavior.rs"]
mod issues_row_waits_behavior;
#[path = "sql_mutations/issues/schema_change_work.rs"]
mod issues_schema_change_work;
#[path = "sql_mutations/issues/schemas.rs"]
mod issues_schemas;
#[path = "sql_mutations/issues/sequence_blocks.rs"]
mod issues_sequence_blocks;
#[path = "sql_mutations/issues/sequences.rs"]
mod issues_sequences;
#[path = "sql_mutations/issues/stored_constraints.rs"]
mod issues_stored_constraints;
#[path = "sql_mutations/issues/table_forms.rs"]
mod issues_table_forms;
#[path = "sql_mutations/issues/table_swaps.rs"]
mod issues_table_swaps;
#[path = "sql_mutations/issues/temporary_tables.rs"]
mod issues_temporary_tables;
#[path = "sql_mutations/issues/transactions.rs"]
mod issues_transactions;
#[path = "sql_mutations/issues/unique.rs"]
mod issues_unique;
#[path = "sql_mutations/issues/upsert_race.rs"]
mod issues_upsert_race;
#[path = "sql_mutations/issues/upserts.rs"]
mod issues_upserts;
#[path = "sql_mutations/issues/write_checks.rs"]
mod issues_write_checks;
#[path = "sql_mutations/issues/write_concurrency.rs"]
mod issues_write_concurrency;
#[path = "sql_mutations/issues/writes.rs"]
mod issues_writes;
#[path = "sql_mutations/dml/joined_column_ambiguity.rs"]
mod joined_column_ambiguity;
#[path = "sql_mutations/dml/joined_source_search_path.rs"]
mod joined_source_search_path;
#[path = "sql_mutations/dml/joined_source_subqueries.rs"]
mod joined_source_subqueries;
#[path = "sql_mutations/dml/joined_unknown_columns.rs"]
mod joined_unknown_columns;
#[path = "json_writes/suite.rs"]
mod json_writes;
#[path = "sql_mutations/constraints/foreign_keys/key_types_of_statements.rs"]
mod key_types_of_statements;
#[path = "sql_mutations/mutations/keyed_dml_lookup.rs"]
mod keyed_dml_lookup;
#[path = "sql_mutations/ddl/like_composite_primary_key.rs"]
mod like_composite_primary_key;
#[path = "sql_mutations/ddl/like_identity_sequence_restart.rs"]
mod like_identity_sequence_restart;
#[path = "sql_mutations/ddl/like_sequence_default_follow.rs"]
mod like_sequence_default_follow;
#[path = "sql_mutations/constraints/foreign_keys/long_cascade_chain.rs"]
mod long_cascade_chain;
#[path = "sql_mutations/ddl/materialized_view_rename.rs"]
mod materialized_view_rename;
#[path = "sql_mutations/ddl/materialized_view_storage_catalogs.rs"]
mod materialized_view_storage_catalogs;
#[path = "sql_mutations/dml/merge_key_reuse.rs"]
mod merge_key_reuse;
#[path = "sql_mutations/dml/merge_returning_star.rs"]
mod merge_returning_star;
#[path = "sql_mutations/ddl/migration_ddl_sequences.rs"]
mod migration_ddl_sequences;
#[path = "sql_mutations/transactions/mixed_mode_transactions.rs"]
mod mixed_mode_transactions;
#[path = "sql_mutations/types/numeric/mixed_numeric_comparisons.rs"]
mod mixed_numeric_comparisons;
#[path = "sql_mutations/constraints/multiple_checks.rs"]
mod multiple_checks;
#[path = "sql_mutations/constraints/numeric_check_equality.rs"]
mod numeric_check_equality;
#[path = "sql_mutations/constraints/unique/on_conflict_resolution.rs"]
mod on_conflict_resolution;
#[path = "sql_mutations/transactions/open_writer_schema_change.rs"]
mod open_writer_schema_change;
#[path = "sql_mutations/dml/outer_aggregate_writes.rs"]
mod outer_aggregate_writes;
#[path = "sql_mutations/dml/outer_id_in_writes.rs"]
mod outer_id_in_writes;
#[path = "sql_mutations/operators/conflict_inference/parameters.rs"]
mod postgresql18_conflict_inference_wave_c;
#[path = "sql_mutations/merge/merge_tuple_assignments/semantics.rs"]
mod postgresql18_merge_tuple_assignments_wave_c;
#[path = "sql_mutations/mutations/statement_atomicity.rs"]
mod postgresql18_mutation_inventory_wave4;
#[path = "sql_mutations/transactions/transaction_isolation.rs"]
mod postgresql18_transaction_isolation;
#[path = "sql_mutations/transactions/transactional_ddl.rs"]
mod postgresql18_transactional_ddl;
#[path = "sql_mutations/ddl/procedure_argument_names.rs"]
mod procedure_argument_names;
#[path = "sql_mutations/ddl/procedure_schema_bodies.rs"]
mod procedure_schema_bodies;
#[path = "sql_mutations/constraints/quoted_check_identifiers.rs"]
mod quoted_check_identifiers;
#[path = "sql_mutations/dml/quoted_with_sources.rs"]
mod quoted_with_sources;
#[path = "sql_mutations/ddl/rebuild_swap_restart.rs"]
mod rebuild_swap_restart;
#[path = "sql_mutations/constraints/foreign_keys/referencing_row_lookup.rs"]
mod referencing_row_lookup;
#[path = "sql_mutations/constraints/foreign_keys/referential_row_claims.rs"]
mod referential_row_claims;
#[path = "sql_mutations/transactions/refresh_beside_writes.rs"]
mod refresh_beside_writes;
#[path = "sql_mutations/ddl/rename_column_follows.rs"]
mod rename_column_follows;
#[path = "sql_mutations/ddl/renamed_sequence_inserts.rs"]
mod renamed_sequence_inserts;
#[path = "sql_mutations/transactions/repeatable_bounds.rs"]
mod repeatable_bounds;
#[path = "sql_mutations/transactions/repeatable_catalog.rs"]
mod repeatable_catalog;
#[path = "sql_mutations/transactions/repeatable_conflicts.rs"]
mod repeatable_conflicts;
#[path = "sql_mutations/transactions/repeatable_read.rs"]
mod repeatable_read;
#[path = "sql_mutations/transactions/repeatable_waits.rs"]
mod repeatable_waits;
#[path = "sql_mutations/ddl/routine_drop_signatures.rs"]
mod routine_drop_signatures;
#[path = "sql_mutations/ddl/routine_language_clause.rs"]
mod routine_language_clause;
#[path = "sql_mutations/dml/row_assignment_outer_names.rs"]
mod row_assignment_outer_names;
#[path = "sql_mutations/dml/row_assignment_own_names.rs"]
mod row_assignment_own_names;
#[path = "sql_mutations/dml/row_image_types.rs"]
mod row_image_types;
#[path = "sql_mutations/transactions/row_wait_workers.rs"]
mod row_wait_workers;
#[path = "sql_mutations/ddl/scalar_index_rename.rs"]
mod scalar_index_rename;
#[path = "sql_mutations/ddl/scalar_index_replacement_guard.rs"]
mod scalar_index_replacement_guard;
#[path = "sql_mutations/ddl/scalar_reindex_repair.rs"]
mod scalar_reindex_repair;
#[path = "sql_mutations/ddl/schema_move_sequences.rs"]
mod schema_move_sequences;
#[path = "sql_mutations/ddl/sequence_detach.rs"]
mod sequence_detach;
#[path = "sql_mutations/ddl/sequence_owner_columns.rs"]
mod sequence_owner_columns;
#[path = "sql_mutations/ddl/sequence_owner_renames.rs"]
mod sequence_owner_renames;
#[path = "sql_mutations/ddl/sequence_owners.rs"]
mod sequence_owners;
#[path = "sql_mutations/ddl/sequence_quoted_names.rs"]
mod sequence_quoted_names;
#[path = "sql_mutations/sequences/setval_text_arguments.rs"]
mod setval_text_arguments;
#[path = "sql_mutations/conflicts/skipped_conflict_returning.rs"]
mod skipped_conflict_returning;
#[path = "sql_mutations/mutations/boolean_adapters.rs"]
mod sql_boolean_adapters;
#[path = "sql_mutations/mutations/boolean_checks.rs"]
mod sql_boolean_checks;
#[path = "sql_mutations/ddl/boolean_ddl_predicates.rs"]
mod sql_boolean_ddl_predicates;
#[path = "sql_mutations/mutations/boolean_contexts.rs"]
mod sql_boolean_mutations;
#[path = "sql_mutations/mutations/constant_planning.rs"]
mod sql_constant_planning;
#[path = "sql_mutations/ddl/staged_drop_columns.rs"]
mod staged_drop_columns;
#[path = "sql_mutations/mutations/staged_index_access.rs"]
mod staged_index_access;
#[path = "sql_mutations/constraints/unique/staged_unique_write_order.rs"]
mod staged_unique_write_order;
#[path = "sql_mutations/dml/starred_sources.rs"]
mod starred_sources;
#[path = "sql_mutations/dml/statement_snapshot_subqueries.rs"]
mod statement_snapshot_subqueries;
#[path = "sql_mutations/transactions/transaction_commit_boundary.rs"]
mod transaction_commit_boundary;
#[path = "sql_mutations/transactions/transaction_errors.rs"]
mod transaction_errors;
#[path = "sql_mutations/transactions/transaction_semantics.rs"]
mod transaction_semantics;
#[path = "sql_mutations/transactions/transaction_staging.rs"]
mod transaction_staging;
#[path = "sql_mutations/transactions/truncate_after_ddl.rs"]
mod truncate_after_ddl;
#[path = "sql_mutations/types/array_column_casts.rs"]
mod type_array_column_casts;
#[path = "sql_mutations/types/array_common_types.rs"]
mod type_array_common_types;
#[path = "sql_mutations/types/arrays/array_input_copy.rs"]
mod type_array_input_copy;
#[path = "sql_mutations/types/array_text_sources.rs"]
mod type_array_text_sources;
#[path = "sql_mutations/types/array_uncertain_types.rs"]
mod type_array_uncertain_types;
#[path = "sql_mutations/types/assigned_float_integers.rs"]
mod type_assigned_float_integers;
#[path = "sql_mutations/types/assigned_number_arrays.rs"]
mod type_assigned_number_arrays;
#[path = "sql_mutations/types/fraction_casts.rs"]
mod type_fraction_casts;
#[path = "sql_mutations/types/json/json_array_copy.rs"]
mod type_json_array_copy;
#[path = "sql_mutations/types/selected_literals.rs"]
mod type_selected_literals;
#[path = "sql_mutations/types/text_assignment.rs"]
mod type_text_assignment;
#[path = "sql_mutations/types/numeric/returning.rs"]
mod types_numeric_returning;
#[path = "sql_mutations/constraints/unique/unique_ddl_reservations.rs"]
mod unique_ddl_reservations;
#[path = "sql_mutations/constraints/unique/reservation_lookup.rs"]
mod unique_reservation_lookup;
#[path = "sql_mutations/constraints/unique/unique_reservations.rs"]
mod unique_reservations;
#[path = "sql_mutations/constraints/unique/schema_change_in_transaction.rs"]
mod unique_schema_change_in_transaction;
#[path = "sql_mutations/constraints/unique/unique_violation_reporting.rs"]
mod unique_violation_reporting;
#[path = "sql_mutations/conflicts/upsert_commit_retry.rs"]
mod upsert_commit_retry;
#[path = "sql_mutations/dml/upsert_statement_view.rs"]
mod upsert_statement_view;
#[path = "sql_mutations/ddl/using_conversions.rs"]
mod using_conversions;
#[path = "sql_mutations/ddl/using_names.rs"]
mod using_names;
#[path = "sql_mutations/ddl/view_dependencies.rs"]
mod view_dependencies;
#[path = "sql_mutations/ddl/view_rename_dependencies.rs"]
mod view_rename_dependencies;
#[path = "sql_mutations/dml/with_names_in_writes.rs"]
mod with_names_in_writes;
#[path = "sql_mutations/dml/with_queries_run_once.rs"]
mod with_queries_run_once;
#[path = "sql_mutations/dml/with_query_column_types.rs"]
mod with_query_column_types;
#[path = "sql_mutations/dml/with_write_functions.rs"]
mod with_write_functions;
#[path = "sql_mutations/dml/write_condition_once.rs"]
mod write_condition_once;
