//! SQL kernels and parser workloads use the existing Cargo benchmark owners.
use super::{
    BenchmarkTier, BenchmarkTimingMode, EvidenceRole, FixtureClass, PerformanceBenchmarkScenario,
    ResultCachePolicy,
};

macro_rules! kernel {
    ($access:literal, $workload:literal, $unit:literal) => {
        scenario!(
            concat!("perf.kernel.", $workload),
            "core_read",
            $access,
            "tier1_hotpath_sql",
            $workload,
            "micro",
            0,
            Tier1,
            Micro,
            Kernel,
            $unit,
            Disabled,
            None,
            None
        )
    };
}

macro_rules! subsystem {
    ($access:literal, $workload:literal, $scale:literal, $rows:literal, $unit:literal) => {
        scenario!(
            concat!("perf.sql.", $workload, ".", $scale),
            "core_read",
            $access,
            "tier2_subsystem_parser",
            $workload,
            $scale,
            $rows,
            Tier2,
            Counted,
            Subsystem,
            $unit,
            Disabled,
            None,
            None
        )
    };
}

pub const KERNELS: &[PerformanceBenchmarkScenario] = &[
    kernel!("column_identifier", "sql_stored_lower", "key"),
    kernel!("column_identifier", "sql_stored_mixed", "key"),
    kernel!("column_identifier", "sql_stored_escaped", "key"),
    kernel!("column_identifier", "sql_stored_unicode_long", "key"),
    kernel!("column_identifier", "sql_field_plain", "key"),
    kernel!("column_identifier", "sql_field_fold", "key"),
    kernel!("column_identifier", "sql_field_delimited", "key"),
    kernel!("column_identifier", "sql_field_escaped", "key"),
    kernel!("column_identifier", "sql_field_long", "key"),
    kernel!("column_identifier", "sql_full_plain", "key"),
    kernel!("column_identifier", "sql_full_qualified", "key"),
    kernel!("column_identifier", "sql_namespace_quoted", "key"),
    kernel!("column_identifier", "sql_namespace_prefixes", "key"),
    kernel!("column_identifier", "sql_label_quoted", "key"),
    kernel!("column_identifier", "sql_display_path", "key"),
    kernel!("column_identifier", "sql_canonical_sql", "key"),
    kernel!("column_identifier", "sql_row_candidates", "key"),
    kernel!("column_identifier", "sql_stored_row_lookup", "key"),
    kernel!("column_identifier", "sql_raw_folded", "key"),
    kernel!("column_identifier", "sql_raw_escaped", "key"),
    kernel!("column_identifier", "sql_match_short", "key"),
    kernel!("column_identifier", "sql_match_fallback", "key"),
    kernel!("column_identifier", "sql_projection_slot", "key"),
    kernel!("column_identifier", "sql_parse_path", "text"),
    kernel!("column_identifier", "sql_parse_sql_limit", "text"),
    kernel!("column_identifier", "sql_parse_unterminated", "text"),
    kernel!("column_identifier", "sql_identifier_path", "text"),
    kernel!("sql_lexical", "sql_dollar_long", "text"),
    kernel!("sql_lexical", "sql_dollar_unclosed", "text"),
    kernel!("sql_lexical", "sql_dollar_end", "text"),
    kernel!("sql_lexical", "sql_escape_prefix", "text"),
    kernel!("sql_lexical", "sql_preflight_comments", "text"),
    kernel!("sql_lexical", "sql_preflight_nested", "text"),
    kernel!("sql_lexical", "sql_preflight_excess", "text"),
    kernel!("sql_lexical", "sql_preflight_invalid", "text"),
    kernel!("sql_lexical", "sql_parameter_scan", "text"),
    kernel!("sql_lexical", "sql_parameter_rewrite", "text"),
    kernel!("sql_expression", "sql_literal_integer", "operation"),
    kernel!("sql_expression", "sql_literal_escape", "operation"),
    kernel!("sql_expression", "sql_operator_precedence", "operation"),
    kernel!("sql_expression", "sql_ast_parameters", "operation"),
    kernel!("sql_expression", "sql_route_select", "operation"),
    kernel!("sql_expression", "sql_default_precision", "operation"),
    kernel!("sql_expression", "sql_function_qualified", "operation"),
    kernel!("sql_expression", "sql_function_miss", "operation"),
];

pub const SUBSYSTEMS: &[PerformanceBenchmarkScenario] = &[
    subsystem!(
        "parser",
        "sql_parser_projection",
        "8-columns",
        1,
        "statement"
    ),
    subsystem!(
        "parser",
        "sql_parser_projection",
        "32-columns",
        1,
        "statement"
    ),
    subsystem!(
        "parser",
        "sql_parser_projection",
        "128-columns",
        1,
        "statement"
    ),
    subsystem!("parser", "sql_parser_grammar", "joins", 1, "statement"),
    subsystem!(
        "parser",
        "sql_parser_grammar",
        "nested_cte_set",
        1,
        "statement"
    ),
    subsystem!("parser", "sql_parser_grammar", "windows", 1, "statement"),
    subsystem!("parser", "sql_parser_grammar", "json_table", 1, "statement"),
    subsystem!(
        "parser",
        "sql_parser_grammar",
        "graph_table",
        1,
        "statement"
    ),
    subsystem!("parser", "sql_parser_grammar", "dml_insert", 1, "statement"),
    subsystem!("parser", "sql_parser_grammar", "dml_update", 1, "statement"),
    subsystem!("parser", "sql_parser_grammar", "dml_delete", 1, "statement"),
    subsystem!("parser", "sql_parser_grammar", "dml_merge", 1, "statement"),
    subsystem!("parser", "sql_parser_grammar", "ddl_table", 1, "statement"),
    subsystem!("parser", "sql_parser_grammar", "ddl_index", 1, "statement"),
    subsystem!(
        "parser",
        "sql_parser_grammar",
        "ddl_routine",
        1,
        "statement"
    ),
    subsystem!(
        "parser",
        "sql_parser_grammar",
        "ddl_maintenance",
        1,
        "statement"
    ),
    subsystem!(
        "parser",
        "sql_parser_diagnostic",
        "incomplete_select",
        1,
        "statement"
    ),
    subsystem!(
        "parser",
        "sql_parser_diagnostic",
        "unterminated_literal",
        1,
        "statement"
    ),
    subsystem!(
        "parser",
        "sql_parser_diagnostic",
        "duplicate_column",
        1,
        "statement"
    ),
    subsystem!(
        "parser",
        "sql_parser_mixed_batch",
        "8-statements",
        8,
        "statement"
    ),
    subsystem!(
        "parser",
        "sql_parser_mixed_batch",
        "32-statements",
        32,
        "statement"
    ),
    subsystem!(
        "parser",
        "sql_parser_mixed_batch",
        "128-statements",
        128,
        "statement"
    ),
    subsystem!("ast", "sql_parser_ast_walk", "8-cached", 8, "statement"),
    subsystem!("ast", "sql_parser_ast_walk", "32-cached", 32, "statement"),
    subsystem!("ast", "sql_parser_ast_walk", "128-cached", 128, "statement"),
    subsystem!(
        "column_identifier",
        "sql_parser_identifier_keys",
        "8-identifiers",
        8,
        "key"
    ),
    subsystem!(
        "column_identifier",
        "sql_parser_identifier_keys",
        "32-identifiers",
        32,
        "key"
    ),
    subsystem!(
        "column_identifier",
        "sql_parser_identifier_keys",
        "128-identifiers",
        128,
        "key"
    ),
    subsystem!("parser", "sql_parser_ast_rebind", "nested", 1, "statement"),
    subsystem!(
        "parser",
        "sql_parser_durable_query",
        "current",
        1,
        "statement"
    ),
    subsystem!(
        "parser",
        "sql_parser_durable_query",
        "legacy_refusal",
        1,
        "statement"
    ),
];
