// sql_queries: one suite per subsystem; shared fixtures stay in support/.

use cassie_test_support::support_pgwire;
use cassie_test_support::support_sql;
use cassie_test_support::support_sql_fixture;
use cassie_test_support::support_sql_script;
use cassie_test_support::support_temp_dirs;
use cassie_test_support::support_type_metadata_contract;
use cassie_test_support::support_waiting_sessions;

#[path = "support/query_correctness_fixture.rs"]
mod query_correctness_fixture;
#[path = "support/alias_fixture.rs"]
mod support_alias_fixture;
#[path = "support/array_order.rs"]
mod support_array_order;
#[path = "support/column_projection_fixture.rs"]
mod support_column_projection_fixture;
#[path = "support/column_store_controls.rs"]
mod support_column_store_controls;
#[path = "support/executor.rs"]
mod support_executor;
#[path = "support/fetch_sql.rs"]
mod support_fetch_sql;
#[path = "support/metrics.rs"]
mod support_metrics;
#[path = "support/mixed_numeric.rs"]
mod support_mixed_numeric;
#[path = "support/primitive_literal_inputs.rs"]
mod support_primitive_literal_inputs;
#[path = "support/query_evidence.rs"]
mod support_query_evidence;
#[path = "support/read_equivalence.rs"]
mod support_read_equivalence;
#[path = "support/regex_cancellation.rs"]
mod support_regex_cancellation;
#[path = "support/relational_evidence.rs"]
mod support_relational_evidence;
#[path = "support/relational_paths.rs"]
mod support_relational_paths;
#[path = "support/relational_qualification.rs"]
mod support_relational_qualification;
#[path = "support/retrieval_phase_evidence.rs"]
mod support_retrieval_phase_evidence;
#[path = "support/relational_qualification/returning_families.rs"]
mod support_returning_families;
#[path = "support/relational_qualification/returning_phases.rs"]
mod support_returning_phases;
#[path = "support/scalar_presentation.rs"]
mod support_scalar_presentation;
#[path = "support/scalar_presentation_restart.rs"]
mod support_scalar_presentation_restart;
#[path = "support/teardown_evidence.rs"]
mod support_teardown_evidence;
#[path = "support/tls.rs"]
mod support_tls;
#[path = "support/typed_join.rs"]
mod support_typed_join;
#[path = "support/wire_queries.rs"]
mod support_wire_queries;

#[path = "planner_controls/planning/adaptive_promotion_evidence.rs"]
mod adaptive_promotion_evidence;
#[path = "executor/resources/admission_control.rs"]
mod admission_control;
#[path = "sql_queries/expressions/alias_integration.rs"]
mod alias_integration;
#[path = "sql_exists_subqueries/subqueries/alias_shadowing.rs"]
mod alias_shadowing;
#[path = "relational_qualification/ancestor_scope.rs"]
mod ancestor_scope;
#[path = "executor/ddl/application_pipeline_schema.rs"]
mod application_pipeline_schema;
#[path = "sql_queries/expressions/array_concat_widths.rs"]
mod array_concat_widths;
#[path = "sql_queries/types/arrays/element_concatenation.rs"]
mod array_element_concatenation;
#[path = "sql_queries/types/temporal/array_element_reads.rs"]
mod array_element_reads;
#[path = "sql_queries/types/temporal/array_element_zones.rs"]
mod array_element_zones;
#[path = "sql_queries/types/arrays/empty_null_scale.rs"]
mod array_empty_null_scale;
#[path = "sql_queries/types/arrays/extra_subscripts.rs"]
mod array_extra_subscripts;
#[path = "sql_queries/types/arrays/jsonb_elements.rs"]
mod array_jsonb_elements;
#[path = "sql_queries/types/temporal/array_precision_text.rs"]
mod array_precision_text;
#[path = "null_safe_predicates/arrays.rs"]
mod arrays;
#[path = "sql_queries/casts/bytea_controls.rs"]
mod bytea_cast_controls;
#[path = "sql_queries/expressions/operators/bytea_concat.rs"]
mod bytea_concat;
#[path = "sql_queries/casts/bytea_decode_int2.rs"]
mod bytea_decode_int2;
#[path = "sql_queries/casts/bytea_decode_int4.rs"]
mod bytea_decode_int4;
#[path = "sql_queries/casts/bytea_decode_int8.rs"]
mod bytea_decode_int8;
#[path = "sql_queries/expressions/operators/bytea_functions.rs"]
mod bytea_functions;
#[path = "sql_queries/casts/bytea_input_controls.rs"]
mod bytea_input_controls;
#[path = "sql_queries/casts/bytea_input_cte.rs"]
mod bytea_input_cte;
#[path = "sql_queries/casts/bytea_input_literal.rs"]
mod bytea_input_literal;
#[path = "sql_queries/casts/bytea_input_text.rs"]
mod bytea_input_text;
#[path = "sql_queries/casts/bytea_int2.rs"]
mod bytea_int2;
#[path = "sql_queries/casts/bytea_int4.rs"]
mod bytea_int4;
#[path = "sql_queries/casts/bytea_int8.rs"]
mod bytea_int8;
#[path = "planner_controls/cache/transaction_qualification.rs"]
mod cache_transaction_qualification;
#[path = "sql_queries/cardinality_admission.rs"]
mod cardinality_admission;
#[path = "sql_queries/relations/case_twin_outer_references.rs"]
mod case_twin_outer_references;
#[path = "sql_queries/projection/cast_output_names.rs"]
mod cast_output_names;
#[path = "sql_queries/types/arrays/character_search.rs"]
mod character_array_search;
#[path = "sql_queries/relational/clause_subqueries.rs"]
mod clause_subqueries;
#[path = "query_scan_controls/scans/column_batch_controls.rs"]
mod column_batch_controls;
#[path = "query_scan_controls/column_store/row_limits.rs"]
mod column_limit;
#[path = "sql_queries/relations/column_list_names.rs"]
mod column_list_names;
#[path = "sql_queries/relations/column_list_rows.rs"]
mod column_list_rows;
#[path = "query_scan_controls/scans/column_store_query_controls.rs"]
mod column_store_query_controls;
#[path = "sql_exists_subqueries/subqueries/correlated_exists.rs"]
mod correlated_exists;
#[path = "sql_derived_sources/ctes/cte_alias_lists.rs"]
mod cte_alias_lists;
#[path = "sql_queries/cte_identity.rs"]
mod cte_identity;
#[path = "sql_queries/ordering/date_order.rs"]
mod date_order;
#[path = "query_scan_controls/column_store/date_predicates.rs"]
mod date_predicates;
#[path = "sql_queries/relations/declared_id_sources.rs"]
mod declared_id_sources;
#[path = "null_safe_predicates/definitions.rs"]
mod definitions;
#[path = "sql_derived_sources/semantics/derived_fulltext_options.rs"]
mod derived_fulltext_options;
#[path = "sql_derived_sources/semantics/derived_function_names.rs"]
mod derived_function_names;
#[path = "sql_derived_sources/predicates/derived_function_types.rs"]
mod derived_function_types;
#[path = "sql_derived_sources/predicates/derived_predicate_typing.rs"]
mod derived_predicate_typing;
#[path = "sql_derived_sources/semantics/derived_result_metadata.rs"]
mod derived_result_metadata;
#[path = "sql_queries/ordering/distinct_on_in_set_operations.rs"]
mod distinct_on_in_set_operations;
#[path = "sql_queries/ordering/distinct_on_output_names.rs"]
mod distinct_on_output_names;
#[path = "planner_controls/planning/execution_result_cache.rs"]
mod execution_result_cache;
#[path = "executor/commands/semantics.rs"]
mod executor_commands;
#[path = "executor/search/fulltext_scoring.rs"]
mod executor_fulltext_scoring;
#[path = "executor/hybrid/hybrid_scoring.rs"]
mod executor_hybrid_scoring;
#[path = "executor/streaming/lane_cache.rs"]
mod executor_lane_cache;
#[path = "executor/resources/limits.rs"]
mod executor_limits;
#[path = "executor/parallel/mod.rs"]
mod executor_parallel;
#[path = "executor/projection/semantics.rs"]
mod executor_projection;
#[path = "executor/sources/query_sources.rs"]
mod executor_query_sources;
#[path = "executor/ordering/sort.rs"]
mod executor_sort;
#[path = "executor/streaming/semantics.rs"]
mod executor_streaming;
#[path = "executor/vectors/vector_scoring.rs"]
mod executor_vector_scoring;
#[path = "sql_exists_subqueries/subqueries/exists_cte_scope.rs"]
mod exists_cte_scope;
#[path = "relational_qualification/exists_having.rs"]
mod exists_having;
#[path = "sql_exists_subqueries/subqueries/exists_in_dml.rs"]
mod exists_in_dml;
#[path = "relational_qualification/exists_order.rs"]
mod exists_order;
#[path = "sql_exists_subqueries/subqueries/exists_outside_where.rs"]
mod exists_outside_where;
#[path = "relational_qualification/exists_returning.rs"]
mod exists_returning;
#[path = "relational_qualification/exists_returning_families.rs"]
mod exists_returning_families;
#[path = "relational_qualification/exists_returning_phases.rs"]
mod exists_returning_phases;
#[path = "relational_qualification/exists_window.rs"]
mod exists_window;
#[path = "relational_qualification/frames.rs"]
mod frames;
#[path = "query_scan_controls/predicates/fulltext_filtered_controls.rs"]
mod fulltext_filtered_controls;
#[path = "sql_queries/functions/function_body_ids.rs"]
mod function_body_ids;
#[path = "sql_queries/functions/function_body_scope.rs"]
mod function_body_scope;
#[path = "sql_queries/functions/function_join_conditions.rs"]
mod function_join_conditions;
#[path = "sql_exists_subqueries/subqueries/having_by_key.rs"]
mod having_by_key;
#[path = "sql_queries/names/hidden_outer_relations.rs"]
mod hidden_outer_relations;
#[path = "relational_qualification/homogeneous_join.rs"]
mod homogeneous_join;
#[path = "sql_queries/grammar/identifiers/case_resolution.rs"]
mod identifier_case_resolution;
#[path = "sql_queries/ordering/index_type_equivalence.rs"]
mod index_type_equivalence;
#[path = "sql_queries/predicates/indexed_conditions.rs"]
mod indexed_conditions;
#[path = "sql_queries/predicates/indexed_first_rows.rs"]
mod indexed_first_rows;
#[path = "sql_queries/predicates/indexed_row_reads.rs"]
mod indexed_row_reads;
#[path = "sql_queries/aggregates/semantics/mod.rs"]
mod integration_sql_aggregates;
#[path = "sql_queries/expressions/conditional/case.rs"]
mod integration_sql_case;
#[path = "sql_queries/ctes/semantics.rs"]
mod integration_sql_ctes;
#[path = "sql_queries/planning/explain.rs"]
mod integration_sql_explain;
#[path = "sql_queries/joins/join_plans.rs"]
mod integration_sql_join_plans;
#[path = "sql_queries/joins/semantics.rs"]
mod integration_sql_joins;
#[path = "sql_queries/comparisons/null_semantics.rs"]
mod integration_sql_null_semantics;
#[path = "sql_queries/type_resolution/numeric_typing.rs"]
mod integration_sql_numeric_typing;
#[path = "sql_queries/ordering/semantics.rs"]
mod integration_sql_ordering;
#[path = "sql_queries/predicates/predicates.rs"]
mod integration_sql_predicates;
#[path = "sql_queries/projection/semantics.rs"]
mod integration_sql_projection;
#[path = "sql_queries/planning/read_path_depth.rs"]
mod integration_sql_read_path_depth;
#[path = "sql_queries/functions/scalar_functions.rs"]
mod integration_sql_scalar_functions;
#[path = "sql_queries/set_operations/sets.rs"]
mod integration_sql_sets;
#[path = "sql_queries/table_free/semantics.rs"]
mod integration_sql_table_free;
#[path = "sql_queries/issues/aggregates.rs"]
mod issues_aggregates;
#[path = "sql_queries/issues/bounded_reads.rs"]
mod issues_bounded_reads;
#[path = "sql_queries/issues/bounded_work.rs"]
mod issues_bounded_work;
#[path = "sql_queries/issues/column_names.rs"]
mod issues_column_names;
#[path = "sql_queries/issues/functions.rs"]
mod issues_functions;
#[path = "sql_queries/issues/hidden_id.rs"]
mod issues_hidden_id;
#[path = "sql_queries/issues/join_forms.rs"]
mod issues_join_forms;
#[path = "sql_queries/issues/joins.rs"]
mod issues_joins;
#[path = "sql_queries/issues/lateral_values.rs"]
mod issues_lateral_values;
#[path = "sql_queries/issues/name_restarts.rs"]
mod issues_name_restarts;
#[path = "sql_queries/issues/names.rs"]
mod issues_names;
#[path = "sql_queries/issues/order_forms.rs"]
mod issues_order_forms;
#[path = "sql_queries/issues/patterns.rs"]
mod issues_patterns;
#[path = "sql_queries/issues/planning.rs"]
mod issues_planning;
#[path = "sql_queries/issues/read_answers.rs"]
mod issues_read_answers;
#[path = "sql_queries/issues/read_memory.rs"]
mod issues_read_memory;
#[path = "sql_queries/issues/read_model_paths.rs"]
mod issues_read_model_paths;
#[path = "sql_queries/issues/review_findings.rs"]
mod issues_review_findings;
#[path = "sql_queries/issues/row_lists.rs"]
mod issues_row_lists;
#[path = "sql_queries/issues/running_totals.rs"]
mod issues_running_totals;
#[path = "sql_queries/issues/scan_work.rs"]
mod issues_scan_work;
#[path = "sql_queries/issues/set_functions.rs"]
mod issues_set_functions;
#[path = "sql_queries/issues/set_operations.rs"]
mod issues_set_operations;
#[path = "sql_queries/issues/sorting.rs"]
mod issues_sorting;
#[path = "sql_queries/issues/subqueries.rs"]
mod issues_subqueries;
#[path = "sql_queries/issues/unrelated_reads.rs"]
mod issues_unrelated_reads;
#[path = "sql_queries/issues/window.rs"]
mod issues_window;
#[path = "sql_queries/issues/window_aggregates.rs"]
mod issues_window_aggregates;
#[path = "sql_queries/issues/with_queries.rs"]
mod issues_with_queries;
#[path = "sql_queries/issues/without_issue.rs"]
mod issues_without_issue;
#[path = "sql_queries/joins/needed_rows.rs"]
mod join_needed_rows;
#[path = "relational_qualification/join_on.rs"]
mod join_on;
#[path = "sql_queries/joins/parenthesized_joins.rs"]
mod join_parentheses;
#[path = "executor/joins/join_scope_and_shape.rs"]
mod join_scope_and_shape;
#[path = "planner_controls/planning/join_selectivity.rs"]
mod join_selectivity;
#[path = "sql_queries/joins/star_order.rs"]
mod join_star_order;
#[path = "sql_queries/joins/whole_row_conditions.rs"]
mod join_whole_rows;
#[path = "relational_qualification/joined_correlation.rs"]
mod joined_correlation;
#[path = "executor/projection/json_fields.rs"]
mod json_fields;
#[path = "sql_queries/types/numeric/jsonb_numeric_boundaries.rs"]
mod jsonb_numeric_boundaries;
#[path = "sql_queries/ctes/jsonb_search_cycle.rs"]
mod jsonb_search_cycle;
#[path = "sql_queries/ordering/jsonb_semantic_keys.rs"]
mod jsonb_semantic_keys;
#[path = "sql_queries/grammar/keyword_boundaries.rs"]
mod keyword_boundaries;
#[path = "sql_queries/ctes/later_query_results.rs"]
mod later_with_query_results;
#[path = "sql_queries/set_returning/lateral_outer_joins.rs"]
mod lateral_outer_joins;
#[path = "sql_queries/relations/listed_join_columns.rs"]
mod listed_join_columns;
#[path = "null_safe_predicates/loaded_materializations.rs"]
mod loaded_materializations;
#[path = "sql_queries/relations/materialized_stars.rs"]
mod materialized_stars;
#[path = "sql_queries/types/numeric/mixed_numeric_comparisons.rs"]
mod mixed_numeric_comparisons;
#[path = "sql_queries/types/numeric/mixed_numeric_join_contracts.rs"]
mod mixed_numeric_joins;
#[path = "sql_queries/types/temporal/mixed_timestamp_joins.rs"]
mod mixed_timestamp_joins;
#[path = "null_safe_predicates/native_paths.rs"]
mod native_paths;
#[path = "relational_qualification/negative.rs"]
mod negative;
#[path = "sql_queries/ordering/numeric_real_order.rs"]
mod numeric_real_order;
#[path = "sql_queries/offset_result_cap.rs"]
mod offset_result_cap;
#[path = "sql_queries/relations/older_definitions.rs"]
mod older_definitions;
#[path = "sql_queries/relations/older_subquery_definitions.rs"]
mod older_subquery_definitions;
#[path = "sql_queries/expressions/operand_literal_types.rs"]
mod operand_literal_types;
#[path = "executor/relational/optimized_read_equivalence.rs"]
mod optimized_read_equivalence;
#[path = "planner_controls/planning/optimizer_memo.rs"]
mod optimizer_memo;
#[path = "sql_queries/ordering/order_by_constant_positions.rs"]
mod order_by_constant_positions;
#[path = "sql_queries/ordering/order_by_expression_names.rs"]
mod order_by_expression_names;
#[path = "sql_queries/ordering/order_by_ordinals.rs"]
mod order_by_ordinals;
#[path = "sql_queries/ordering/order_by_output_name.rs"]
mod order_by_output_name;
#[path = "sql_queries/ordering/order_by_shared_names.rs"]
mod order_by_shared_names;
#[path = "sql_queries/ordering/order_by_star_positions.rs"]
mod order_by_star_positions;
#[path = "sql_queries/expressions/order_by_swapped_alias.rs"]
mod order_by_swapped_alias;
#[path = "sql_queries/relations/outer_aggregate_references.rs"]
mod outer_aggregate_references;
#[path = "sql_queries/relations/outer_id_references.rs"]
mod outer_id_references;
#[path = "sql_queries/ordering/output_named_like_alias.rs"]
mod output_named_like_alias;
#[path = "sql_queries/names/own_qualified_references.rs"]
mod own_qualified_references;
#[path = "sql_exists_subqueries/subqueries/own_table.rs"]
mod own_table;
#[path = "relational_qualification/pagination.rs"]
mod pagination;
#[path = "sql_queries/ordering/parenthesized_query_clauses.rs"]
mod parenthesized_query_clauses;
#[path = "sql_queries/relations/passed_outer_columns.rs"]
mod passed_outer_columns;
#[path = "relational_qualification/paths.rs"]
mod paths;
#[path = "sql_queries/functions/string/pattern_extraction.rs"]
mod pattern_extraction;
#[path = "planner_controls/planning/plan_cache/mod.rs"]
mod plan_cache;
#[path = "planner_controls/aggregates/planner_aggregates_sets.rs"]
mod planner_aggregates_sets;
#[path = "planner_controls/planning/planner_commands.rs"]
mod planner_commands;
#[path = "planner_controls/planning/planner_costs.rs"]
mod planner_costs;
#[path = "planner_controls/planning/planner_estimates.rs"]
mod planner_estimates;
#[path = "planner_controls/indexes/planner_indexes.rs"]
mod planner_indexes;
#[path = "planner_controls/planning/planner_logical.rs"]
mod planner_logical;
#[path = "planner_controls/planning/planner_physical.rs"]
mod planner_physical;
#[path = "planner_controls/planning/planner_read_path_depth.rs"]
mod planner_read_path_depth;
#[path = "relational_qualification/positive_variants.rs"]
mod positive_variants;
#[path = "sql_queries/expressions/predicate_precedence.rs"]
mod predicate_precedence;
#[path = "relational_qualification/primary.rs"]
mod primary;
#[path = "sql_queries/joins/qualified_names.rs"]
mod qualified_join_names;
#[path = "sql_queries/ordering/qualified_order_names.rs"]
mod qualified_order_names;
#[path = "sql_queries/set_operations/quantifiers_cte.rs"]
mod quantifiers_cte;
#[path = "sql_queries/set_operations/quantifiers_left_association.rs"]
mod quantifiers_left_association;
#[path = "sql_queries/set_operations/quantifiers_precedence.rs"]
mod quantifiers_precedence;
#[path = "sql_queries/set_operations/quantifiers_probes.rs"]
mod quantifiers_probes;
#[path = "sql_queries/set_operations/quantifiers_scoped.rs"]
mod quantifiers_scoped;
#[path = "sql_queries/set_operations/quantifiers_select.rs"]
mod quantifiers_select;
#[path = "sql_queries/set_operations/quantifiers_values.rs"]
mod quantifiers_values;
#[path = "planner_controls/cancellation/query_cancellation.rs"]
mod query_cancellation;
#[path = "planner_controls/planning/query_promotion_evidence.rs"]
mod query_promotion_evidence;
#[path = "query_scan_controls/resources/query_resource_controls.rs"]
mod query_resource_controls;
#[path = "sql_queries/names/quoted_lateral_names.rs"]
mod quoted_lateral_names;
#[path = "sql_queries/ctes/recursive_cte_semantics.rs"]
mod recursive_cte_semantics;
#[path = "sql_derived_sources/semantics/relation_function_names.rs"]
mod relation_function_names;
#[path = "sql_queries/relational/relational_promotion_evidence.rs"]
mod relational_promotion_evidence;
#[path = "sql_queries/relational/relational_semantic_correctness.rs"]
mod relational_semantic_correctness;
#[path = "sql_queries/names/reserved_id_alter_table_shadowing.rs"]
mod reserved_id_alter_table_shadowing;
#[path = "sql_queries/names/reserved_id_payload_keys.rs"]
mod reserved_id_payload_keys;
#[path = "sql_queries/names/reserved_id_row_identity_column.rs"]
mod reserved_id_row_identity_column;
#[path = "sql_queries/names/reserved_id_source_resolution.rs"]
mod reserved_id_source_resolution;
#[path = "query_scan_controls/scans/normalized_query_controls.rs"]
mod rest_normalized_query_controls;
#[path = "query_scan_controls/cancellation/request_cancellation.rs"]
mod rest_request_cancellation;
#[path = "null_safe_predicates/restored_definitions.rs"]
mod restored_definitions;
#[path = "sql_exists_subqueries/subqueries/run_once.rs"]
mod run_once;
#[path = "null_safe_predicates/runtime.rs"]
mod runtime;
#[path = "null_safe_predicates/scalar.rs"]
mod scalar;
#[path = "sql_queries/functions/scalar_functions/runtime.rs"]
mod scalar_functions;
#[path = "query_scan_controls/resources/scalar_index_resource_controls.rs"]
mod scalar_index_resource_controls;
#[path = "sql_queries/types/temporal/session_zone_defaults.rs"]
mod session_zone_defaults;
#[path = "sql_queries/types/temporal/session_zone_forms.rs"]
mod session_zone_forms;
#[path = "sql_set_operations/set_operations/set_operation_chains.rs"]
mod set_operation_chains;
#[path = "sql_set_operations/set_operations/set_operation_names.rs"]
mod set_operation_names;
#[path = "sql_set_operations/set_operations/set_operation_row_caps.rs"]
mod set_operation_row_caps;
#[path = "sql_set_operations/set_operations/set_operation_views.rs"]
mod set_operation_views;
#[path = "sql_set_operations/set_operations/set_operation_widths.rs"]
mod set_operation_widths;
#[path = "sql_queries/names/set_order_names.rs"]
mod set_order_names;
#[path = "query_scan_controls/scans/specialized_query_controls.rs"]
mod specialized_query_controls;
#[path = "query_scan_controls/scans/specialized_query_controls_retrieval.rs"]
mod specialized_query_controls_retrieval;
#[path = "sql_queries/expressions/aliases.rs"]
mod sql_aliases;
#[path = "sql_queries/expressions/boolean_array_literals.rs"]
mod sql_boolean_array_literals;
#[path = "sql_queries/expressions/boolean_contexts.rs"]
mod sql_boolean_contexts;
#[path = "sql_exists_subqueries/boolean_contexts.rs"]
mod sql_boolean_exists;
#[path = "sql_queries/expressions/conditional/coalesce_promotion.rs"]
mod sql_coalesce_promotion;
#[path = "sql_queries/expressions/conditional/conditional_expressions.rs"]
mod sql_conditional_expressions;
#[path = "sql_queries/expressions/constant_planning.rs"]
mod sql_constant_planning;
#[path = "sql_contextual_literals/suite.rs"]
mod sql_contextual_literals;
#[path = "sql_exists_subqueries/mod.rs"]
mod sql_exists_subqueries;
#[path = "sql_exists_subqueries/target_elision.rs"]
mod sql_exists_target_elision;
#[path = "sql_queries/relations/nested_outer_references.rs"]
mod sql_nested_outer_references;
#[path = "sql_queries/expressions/pagination.rs"]
mod sql_pagination;
#[path = "sql_queries/parameters/parameter_signatures.rs"]
mod sql_parameter_signatures;
#[path = "sql_queries/mod.rs"]
mod sql_queries;
#[path = "sql_relation_identifiers/suite.rs"]
mod sql_relation_identifiers;
#[path = "sql_queries/expressions/sql_semantic_regressions.rs"]
mod sql_semantic_regressions;
#[path = "sql_queries/type_resolution/derived_subquery_columns.rs"]
mod sql_type_derived_subquery_columns;
#[path = "sql_queries/type_resolution/output_wildcard_boundary.rs"]
mod sql_type_output_wildcard_boundary;
#[path = "sql_queries/casts/sql_typed_literal_predicates.rs"]
mod sql_typed_literal_predicates;
#[path = "sql_queries/projection/star_position.rs"]
mod star_position;
#[path = "planner_controls/planning/statement_routes.rs"]
mod statement_routes;
#[path = "sql_queries/aggregates/statistical/windows.rs"]
mod statistical_windows;
#[path = "null_safe_predicates/syntax.rs"]
mod syntax;
#[path = "temporal_predicate_literals/types/temporal/semantics.rs"]
mod temporal_predicate_literals;
#[path = "sql_queries/types/temporal/text_clock_defaults.rs"]
mod text_clock_defaults;
#[path = "sql_queries/functions/string/text_conversion.rs"]
mod text_conversion;
#[path = "sql_queries/types/temporal/time_with_interval.rs"]
mod time_with_interval;
#[path = "sql_queries/casts/cast_promotion_evidence.rs"]
mod type_cast_promotion_evidence;
#[path = "executor/relational/typed_alias_bound_integration.rs"]
mod typed_alias_bound_integration;
#[path = "executor/ordering/typed_array_ordering.rs"]
mod typed_array_ordering;
#[path = "sql_queries/casts/typed_constants.rs"]
mod typed_constants;
#[path = "sql_queries/joins/typed_join.rs"]
mod typed_join;
#[path = "sql_queries/casts/typed_literal_canonicalization.rs"]
mod typed_literal_canonicalization;
#[path = "executor/relational/typed_relational_phase_equivalence.rs"]
mod typed_relational_phase_equivalence;
#[path = "sql_queries/relations/values_cast_controls.rs"]
mod values_cast_controls;
#[path = "sql_queries/relations/values_cast_text.rs"]
mod values_cast_text;
#[path = "sql_queries/casts/varchar_controls.rs"]
mod varchar_controls;
#[path = "sql_queries/casts/varchar_cte.rs"]
mod varchar_cte;
#[path = "sql_queries/casts/varchar_derived.rs"]
mod varchar_derived;
#[path = "sql_queries/casts/varchar_scalar.rs"]
mod varchar_scalar;
#[path = "sql_queries/casts/varchar_set.rs"]
mod varchar_set;
#[path = "sql_queries/casts/varchar_values.rs"]
mod varchar_values;
#[path = "query_scan_controls/scans/vector_ann_concurrency.rs"]
mod vector_ann_concurrency;
#[path = "query_scan_controls/column_store/vector_waves.rs"]
mod vector_waves;
#[path = "null_safe_predicates/versioned_definitions.rs"]
mod versioned_definitions;
#[path = "sql_queries/windows/window_frame_empty_ranges.rs"]
mod window_frame_empty_ranges;
#[path = "sql_queries/windows/window_frame_validation.rs"]
mod window_frame_validation;
#[path = "sql_queries/windows/window_frames.rs"]
mod window_frames;
