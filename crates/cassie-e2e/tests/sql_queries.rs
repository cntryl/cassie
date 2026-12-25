#[path = "sql_queries/types/numeric/mixed_numeric_comparisons.rs"]
mod mixed_numeric_comparisons;
#[path = "sql_queries/types/numeric/mixed_numeric_join_contracts.rs"]
mod mixed_numeric_joins;
#[path = "support/mixed_numeric.rs"]
mod support_mixed_numeric;

#[path = "sql_queries/parameters/parameter_signatures.rs"]
mod sql_parameter_signatures;

#[path = "support/alias_fixture.rs"]
mod support_alias_fixture;

#[path = "support/query_correctness_fixture.rs"]
mod query_correctness_fixture;

#[path = "sql_queries/cte_identity.rs"]
mod cte_identity;

#[path = "sql_queries/cardinality_admission.rs"]
mod cardinality_admission;

#[path = "sql_queries/offset_result_cap.rs"]
mod offset_result_cap;

#[path = "sql_queries/expressions/alias_integration.rs"]
mod alias_integration;

#[path = "sql_queries/expressions/order_by_swapped_alias.rs"]
mod order_by_swapped_alias;

#[path = "sql_queries/expressions/predicate_precedence.rs"]
mod predicate_precedence;

#[path = "sql_queries/expressions/conditional/conditional_expressions.rs"]
mod sql_conditional_expressions;
#[path = "sql_queries/expressions/constant_planning.rs"]
mod sql_constant_planning;

#[path = "sql_queries/expressions/conditional/coalesce_promotion.rs"]
mod sql_coalesce_promotion;

// Consolidated integration suite: sql_queries.
// Shared fixtures live in tests/support; former test targets remain named modules.

use cassie_test_support::support_pgwire;
#[path = "support/regex_cancellation.rs"]
mod support_regex_cancellation;
#[path = "support/relational_evidence.rs"]
mod support_relational_evidence;
use cassie_test_support::support_sql;
use cassie_test_support::support_sql_fixture;
#[path = "support/wire_queries.rs"]
mod support_type_metadata_contract;

#[path = "sql_queries/expressions/boolean_array_literals.rs"]
mod sql_boolean_array_literals;

#[path = "sql_queries/expressions/boolean_contexts.rs"]
mod sql_boolean_contexts;

#[path = "sql_queries/type_resolution/output_wildcard_boundary.rs"]
mod sql_type_output_wildcard_boundary;

#[path = "sql_queries/expressions/pagination.rs"]
mod sql_pagination;

#[path = "sql_queries/expressions/aliases.rs"]
mod sql_aliases;

#[path = "sql_queries/mod.rs"]
mod sql_queries;

#[path = "sql_queries/relational/relational_promotion_evidence.rs"]
mod relational_promotion_evidence;

// Formerly tests/integration_sql_aggregates.rs.
#[path = "sql_queries/aggregates/semantics/mod.rs"]
mod integration_sql_aggregates;

// Formerly tests/integration_sql_ctes.rs.
#[path = "sql_queries/ctes/semantics.rs"]
mod integration_sql_ctes;
#[path = "sql_queries/ctes/later_query_results.rs"]
mod later_with_query_results;

// Formerly tests/integration_sql_explain.rs.
#[path = "sql_queries/planning/explain.rs"]
mod integration_sql_explain;
#[path = "sql_queries/joins/needed_rows.rs"]
mod join_needed_rows;
// Formerly tests/integration_sql_join_plans.rs.
#[path = "sql_queries/joins/join_plans.rs"]
mod integration_sql_join_plans;

// Formerly tests/integration_sql_joins.rs.
#[path = "sql_queries/joins/semantics.rs"]
mod integration_sql_joins;

// Formerly tests/integration_sql_null_semantics.rs.
#[path = "sql_queries/comparisons/null_semantics.rs"]
mod integration_sql_null_semantics;

// A column qualified by the query's own single relation (`t.col FROM t`)
// names the same column as the bare spelling on every read path.
#[path = "sql_queries/names/own_qualified_references.rs"]
mod own_qualified_references;

#[path = "sql_queries/names/quoted_lateral_names.rs"]
mod quoted_lateral_names;

#[path = "sql_queries/names/hidden_outer_relations.rs"]
mod hidden_outer_relations;

#[path = "sql_queries/names/set_order_names.rs"]
mod set_order_names;

// Formerly tests/integration_sql_ordering.rs.
#[path = "sql_queries/ordering/semantics.rs"]
mod integration_sql_ordering;

// Formerly tests/integration_sql_predicates.rs.
#[path = "sql_queries/predicates/indexed_conditions.rs"]
mod indexed_conditions;
#[path = "sql_queries/predicates/indexed_first_rows.rs"]
mod indexed_first_rows;
#[path = "sql_queries/predicates/indexed_row_reads.rs"]
mod indexed_row_reads;
#[path = "sql_queries/predicates/predicates.rs"]
mod integration_sql_predicates;

// Formerly tests/integration_sql_projection.rs.
#[path = "sql_queries/projection/semantics.rs"]
mod integration_sql_projection;

#[path = "sql_queries/projection/cast_output_names.rs"]
mod cast_output_names;
#[path = "sql_queries/projection/star_position.rs"]
mod star_position;

// Formerly tests/integration_sql_read_path_depth.rs.
#[path = "sql_queries/planning/read_path_depth.rs"]
mod integration_sql_read_path_depth;

// Formerly tests/integration_sql_scalar_functions.rs.
#[path = "sql_queries/functions/scalar_functions.rs"]
mod integration_sql_scalar_functions;
// Formerly tests/integration_sql_sets.rs.
#[path = "sql_queries/expressions/conditional/case.rs"]
mod integration_sql_case;

// PostgreSQL-aligned numeric result typing: literal typing, CASE result
// unification, COUNT, integer division, and overflow reporting.
#[path = "sql_queries/type_resolution/numeric_typing.rs"]
mod integration_sql_numeric_typing;

#[path = "sql_queries/type_resolution/derived_subquery_columns.rs"]
mod sql_type_derived_subquery_columns;

#[path = "sql_queries/relations/nested_outer_references.rs"]
mod sql_nested_outer_references;

#[path = "sql_queries/relations/passed_outer_columns.rs"]
mod passed_outer_columns;

#[path = "sql_queries/relations/outer_id_references.rs"]
mod outer_id_references;

#[path = "sql_queries/relations/outer_aggregate_references.rs"]
mod outer_aggregate_references;

#[path = "sql_queries/relations/declared_id_sources.rs"]
mod declared_id_sources;

#[path = "sql_queries/relations/listed_join_columns.rs"]
mod listed_join_columns;

#[path = "sql_queries/relations/case_twin_outer_references.rs"]
mod case_twin_outer_references;

// Formerly tests/integration_sql_sets.rs.
#[path = "sql_queries/set_operations/sets.rs"]
mod integration_sql_sets;

// Formerly tests/integration_sql_table_free.rs.
#[path = "sql_queries/table_free/semantics.rs"]
mod integration_sql_table_free;

// Formerly tests/recursive_cte_semantics.rs.
#[path = "sql_queries/ctes/recursive_cte_semantics.rs"]
mod recursive_cte_semantics;

// Formerly tests/relational_semantic_correctness.rs.
#[path = "sql_queries/relational/relational_semantic_correctness.rs"]
mod relational_semantic_correctness;

#[path = "sql_queries/relational/clause_subqueries.rs"]
mod clause_subqueries;

// Formerly tests/scalar_functions.rs.
#[path = "sql_queries/functions/scalar_functions/runtime.rs"]
mod scalar_functions;

#[path = "sql_queries/functions/function_body_scope.rs"]
mod function_body_scope;

#[path = "sql_queries/functions/function_body_ids.rs"]
mod function_body_ids;

#[path = "sql_queries/functions/function_join_conditions.rs"]
mod function_join_conditions;

// Formerly tests/sql_semantic_regressions.rs.
#[path = "sql_queries/expressions/sql_semantic_regressions.rs"]
mod sql_semantic_regressions;
// Formerly tests/window_frames.rs.
#[path = "sql_queries/windows/window_frame_empty_ranges.rs"]
mod window_frame_empty_ranges;
#[path = "sql_queries/windows/window_frame_validation.rs"]
mod window_frame_validation;
#[path = "sql_queries/windows/window_frames.rs"]
mod window_frames;

// Formerly tests/sql_typed_literal_predicates.rs.
#[path = "sql_queries/casts/sql_typed_literal_predicates.rs"]
mod sql_typed_literal_predicates;

// Formerly tests/typed_literal_canonicalization.rs.
#[path = "sql_queries/casts/typed_constants.rs"]
mod typed_constants;
#[path = "sql_queries/casts/typed_literal_canonicalization.rs"]
mod typed_literal_canonicalization;

// Promotion evidence for the "Types and casts" row in docs/feature-support.md,
// tracked in docs/query-promotion-evidence.md. A boundary-value matrix rather
// than a seeded differential fixture: CAST has no alternate access path to
// compare against, so evidence here is exact-value and exact-error coverage
// at every documented type's representable range and rejection boundary.
#[path = "sql_queries/casts/cast_promotion_evidence.rs"]
mod type_cast_promotion_evidence;

// Regressions for issue #276. Rows carry the internal document identity only
// under the reserved `_id` key, and a bare `id` is rewritten to it at the
// logical-plan level (see `planner::logical::reserved_id`). That rewrite has
// to reach every source shape: a plan built anywhere but the planner's own
// entry points once missed it, and `id` then resolved to nothing at all —
// silently NULL, including into a table on `INSERT ... SELECT`.
#[path = "sql_queries/names/reserved_id_source_resolution.rs"]
mod reserved_id_source_resolution;

// Dropping a declared `id` column is newly permitted, and it moves a table
// from "declares its own `id`" to "resolves `id` to the internal identity"
// while its documents were written under the old schema. `SELECT *` must
// still report exactly one `id` column and a row of matching width; a row
// wider than its own column list desynchronizes the pgwire
// RowDescription/DataRow pair.
#[path = "sql_queries/names/reserved_id_payload_keys.rs"]
mod reserved_id_payload_keys;

// `_id` is the documented, always-available name for the internal row
// identity. A bare `id` means that identity only against a base table that
// declares no `id` column of its own; a derived relation that does not
// project `id` has no such column and must reject the reference.
#[path = "sql_queries/names/reserved_id_row_identity_column.rs"]
mod reserved_id_row_identity_column;

// `ALTER TABLE ... ADD COLUMN id` changes what a bare `id` means for the
// table: the new ordinary column shadows the internal-identity alias, and
// rows written before the change read back NULL for it. `_id` keeps naming
// the identity throughout, and dropping the column restores the alias.
#[path = "sql_queries/names/reserved_id_alter_table_shadowing.rs"]
mod reserved_id_alter_table_shadowing;

// ORDER BY <ordinal> sorts by the n-th output column of the SELECT list.
#[path = "sql_queries/ordering/order_by_ordinals.rs"]
mod order_by_ordinals;

#[path = "sql_queries/ordering/order_by_star_positions.rs"]
mod order_by_star_positions;

#[path = "sql_queries/ordering/order_by_constant_positions.rs"]
mod order_by_constant_positions;

#[path = "sql_queries/ordering/order_by_shared_names.rs"]
mod order_by_shared_names;

#[path = "sql_queries/ordering/distinct_on_in_set_operations.rs"]
mod distinct_on_in_set_operations;
#[path = "sql_queries/ordering/distinct_on_output_names.rs"]
mod distinct_on_output_names;

#[path = "sql_queries/ordering/output_named_like_alias.rs"]
mod output_named_like_alias;

#[path = "sql_queries/ordering/qualified_order_names.rs"]
mod qualified_order_names;

#[path = "sql_queries/ordering/parenthesized_query_clauses.rs"]
mod parenthesized_query_clauses;

#[path = "sql_queries/ordering/order_by_expression_names.rs"]
mod order_by_expression_names;

#[path = "sql_queries/ordering/order_by_output_name.rs"]
mod order_by_output_name;

#[path = "sql_queries/grammar/identifiers/case_resolution.rs"]
mod identifier_case_resolution;

#[path = "support/typed_join.rs"]
mod support_typed_join;
#[path = "sql_queries/joins/typed_join.rs"]
mod typed_join;

#[path = "support/scalar_presentation.rs"]
mod support_scalar_presentation;

#[path = "support/scalar_presentation_restart.rs"]
mod support_scalar_presentation_restart;

#[path = "support/primitive_literal_inputs.rs"]
mod support_primitive_literal_inputs;

#[path = "support/fetch_sql.rs"]
mod support_fetch_sql;

#[path = "sql_queries/set_operations/quantifiers_select.rs"]
mod quantifiers_select;

#[path = "sql_queries/set_operations/quantifiers_values.rs"]
mod quantifiers_values;

#[path = "sql_queries/set_operations/quantifiers_scoped.rs"]
mod quantifiers_scoped;

#[path = "sql_queries/set_operations/quantifiers_cte.rs"]
mod quantifiers_cte;

#[path = "sql_queries/set_operations/quantifiers_precedence.rs"]
mod quantifiers_precedence;

#[path = "sql_queries/set_operations/quantifiers_left_association.rs"]
mod quantifiers_left_association;

#[path = "sql_queries/set_operations/quantifiers_probes.rs"]
mod quantifiers_probes;

#[path = "sql_queries/types/arrays/extra_subscripts.rs"]
mod array_extra_subscripts;

#[path = "sql_queries/relations/values_cast_text.rs"]
mod values_cast_text;

#[path = "sql_queries/relations/values_cast_controls.rs"]
mod values_cast_controls;

#[path = "sql_queries/relations/column_list_names.rs"]
mod column_list_names;

#[path = "sql_queries/relations/column_list_rows.rs"]
mod column_list_rows;

#[path = "sql_queries/relations/materialized_stars.rs"]
mod materialized_stars;

#[path = "sql_queries/relations/older_definitions.rs"]
mod older_definitions;

#[path = "sql_queries/relations/older_subquery_definitions.rs"]
mod older_subquery_definitions;

#[path = "sql_queries/joins/qualified_names.rs"]
mod qualified_join_names;

#[path = "sql_queries/casts/varchar_scalar.rs"]
mod varchar_scalar;

#[path = "sql_queries/casts/varchar_values.rs"]
mod varchar_values;

#[path = "sql_queries/casts/varchar_derived.rs"]
mod varchar_derived;

#[path = "sql_queries/casts/varchar_cte.rs"]
mod varchar_cte;

#[path = "sql_queries/casts/varchar_set.rs"]
mod varchar_set;

#[path = "sql_queries/casts/varchar_controls.rs"]
mod varchar_controls;

#[path = "sql_queries/casts/bytea_int2.rs"]
mod bytea_int2;

#[path = "sql_queries/casts/bytea_int4.rs"]
mod bytea_int4;

#[path = "sql_queries/casts/bytea_int8.rs"]
mod bytea_int8;

#[path = "sql_queries/casts/bytea_decode_int2.rs"]
mod bytea_decode_int2;

#[path = "sql_queries/casts/bytea_decode_int4.rs"]
mod bytea_decode_int4;

#[path = "sql_queries/casts/bytea_decode_int8.rs"]
mod bytea_decode_int8;

#[path = "sql_queries/casts/bytea_controls.rs"]
mod bytea_cast_controls;

#[path = "sql_queries/casts/bytea_input_literal.rs"]
mod bytea_input_literal;

#[path = "sql_queries/casts/bytea_input_text.rs"]
mod bytea_input_text;

#[path = "sql_queries/casts/bytea_input_cte.rs"]
mod bytea_input_cte;

#[path = "sql_queries/casts/bytea_input_controls.rs"]
mod bytea_input_controls;

#[path = "sql_queries/expressions/operators/bytea_concat.rs"]
mod bytea_concat;

#[path = "sql_queries/expressions/operators/bytea_functions.rs"]
mod bytea_functions;

#[path = "sql_queries/ordering/date_order.rs"]
mod date_order;
#[path = "sql_queries/ordering/index_type_equivalence.rs"]
mod index_type_equivalence;
#[path = "sql_queries/ordering/jsonb_semantic_keys.rs"]
mod jsonb_semantic_keys;
#[path = "sql_queries/ordering/numeric_real_order.rs"]
mod numeric_real_order;

#[path = "sql_queries/types/numeric/jsonb_numeric_boundaries.rs"]
mod jsonb_numeric_boundaries;
#[path = "sql_queries/aggregates/statistical/windows.rs"]
mod statistical_windows;

#[path = "sql_queries/ctes/jsonb_search_cycle.rs"]
mod jsonb_search_cycle;

#[path = "sql_queries/set_returning/lateral_outer_joins.rs"]
mod lateral_outer_joins;

#[path = "sql_queries/grammar/keyword_boundaries.rs"]
mod keyword_boundaries;

#[path = "sql_queries/joins/star_order.rs"]
mod join_star_order;

#[path = "sql_queries/types/temporal/session_zone_forms.rs"]
mod session_zone_forms;

#[path = "sql_queries/types/temporal/session_zone_defaults.rs"]
mod session_zone_defaults;

#[path = "sql_queries/functions/string/text_conversion.rs"]
mod text_conversion;

#[path = "sql_queries/types/arrays/empty_null_scale.rs"]
mod array_empty_null_scale;

#[path = "sql_queries/types/temporal/text_clock_defaults.rs"]
mod text_clock_defaults;

#[path = "sql_queries/joins/parenthesized_joins.rs"]
mod join_parentheses;

#[path = "sql_queries/functions/string/pattern_extraction.rs"]
mod pattern_extraction;

#[path = "sql_queries/joins/whole_row_conditions.rs"]
mod join_whole_rows;

#[path = "sql_queries/types/arrays/jsonb_elements.rs"]
mod array_jsonb_elements;

#[path = "sql_queries/types/temporal/array_element_zones.rs"]
mod array_element_zones;

#[path = "sql_queries/types/temporal/time_with_interval.rs"]
mod time_with_interval;

#[path = "sql_queries/types/arrays/element_concatenation.rs"]
mod array_element_concatenation;

#[path = "sql_queries/types/temporal/mixed_timestamp_joins.rs"]
mod mixed_timestamp_joins;

#[path = "sql_queries/expressions/operand_literal_types.rs"]
mod operand_literal_types;

#[path = "sql_queries/types/arrays/character_search.rs"]
mod character_array_search;

#[path = "sql_queries/types/temporal/array_element_reads.rs"]
mod array_element_reads;

#[path = "sql_queries/expressions/array_concat_widths.rs"]
mod array_concat_widths;

#[path = "sql_queries/types/temporal/array_precision_text.rs"]
mod array_precision_text;
