//! Engine compatibility facade over the binder-owned parser entrypoints.

pub use cassie_binder::parser::{
    dollar_quoted_content, dollar_quoted_end, escape_string_prefix,
    is_concurrent_materialized_view_refresh, max_positional_parameter, parse_data_type_in_scope,
    parse_expression, parse_statement, parse_terminal_transaction_control, parse_transaction_modes,
    preflight_sql, substitute_positional_parameters, with_domain_scope, with_enum_scope,
    with_type_scope, DomainResolver, EnumResolver, SqlError, SqlErrorKind, TypeResolver,
};

#[cfg(test)]
#[path = "parser/expr_recursion_tests.rs"]
mod expr_recursion_tests;

#[cfg(test)]
#[path = "parser/expr_recursion_tests.rs"]
mod expr_recursion_tests;
