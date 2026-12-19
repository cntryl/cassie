//! Engine diagnostics for the persisted syntax contract.

use crate::ast::{CreateRollupStatement, Expr, ParsedStatement};
use cassie_catalog::catalog::{
    FieldConstraint, IndexMeta, MaterializedProjectionMeta, RollupMeta, ViewMeta,
};
use cassie_runtime::CassieError;

use cassie_sql::definition_guard as syntax;
pub use syntax::null_safe_default;

/// Reports a persisted-syntax violation as the query error.
#[must_use]
pub fn definition_error(error: syntax::DefinitionError) -> CassieError {
    match error {
        syntax::DefinitionError::Unsupported(message) => CassieError::Unsupported(message),
        syntax::DefinitionError::Execution(message) => CassieError::Execution(message),
    }
}

/// Validates a persisted expression.
///
/// # Errors
/// Returns a definition guard `CassieError` when the syntax is unsupported.
pub fn expression(expr: &Expr) -> Result<(), CassieError> {
    syntax::expression(expr).map_err(definition_error)
}

/// Validates persisted SQL text.
///
/// # Errors
/// Returns a definition guard `CassieError` when the syntax is unsupported.
pub fn query_sql(sql: &str) -> Result<(), CassieError> {
    syntax::query_sql(sql).map_err(definition_error)
}

/// Validates a persisted parsed statement.
///
/// # Errors
/// Returns a definition guard `CassieError` when the syntax is unsupported.
pub fn statement(query: &ParsedStatement) -> Result<(), CassieError> {
    syntax::statement(query).map_err(definition_error)
}

/// Validates a persisted rollup definition.
///
/// # Errors
/// Returns a definition guard `CassieError` when the syntax is unsupported.
pub fn create_rollup(definition: &CreateRollupStatement) -> Result<(), CassieError> {
    syntax::create_rollup(definition).map_err(definition_error)
}

/// Validates a legacy persisted expression.
///
/// # Errors
/// Returns a definition guard `CassieError` when the syntax is unsupported.
pub fn legacy_expression(expr: &Expr) -> Result<(), CassieError> {
    syntax::legacy_expression(expr).map_err(definition_error)
}

/// Validates a legacy persisted expression string.
///
/// # Errors
/// Returns a definition guard `CassieError` when the syntax is unsupported.
pub fn legacy_expression_sql(sql: &str) -> Result<(), CassieError> {
    syntax::legacy_expression_sql(sql).map_err(definition_error)
}

/// Validates legacy persisted SQL text.
///
/// # Errors
/// Returns a definition guard `CassieError` when the syntax is unsupported.
pub fn legacy_query_sql(sql: &str) -> Result<(), CassieError> {
    syntax::legacy_query_sql(sql).map_err(definition_error)
}

/// Validates a legacy persisted parsed statement.
///
/// # Errors
/// Returns a definition guard `CassieError` when the syntax is unsupported.
pub fn legacy_statement(query: &ParsedStatement) -> Result<(), CassieError> {
    syntax::legacy_statement(query).map_err(definition_error)
}

/// Validates persisted field constraints.
///
/// # Errors
/// Returns a definition guard `CassieError` when the syntax is unsupported.
pub fn constraints(constraints: &[FieldConstraint]) -> Result<(), CassieError> {
    syntax::constraints(constraints).map_err(definition_error)
}

/// Validates persisted index syntax.
///
/// # Errors
/// Returns a definition guard `CassieError` when the syntax is unsupported.
pub fn index(metadata: &IndexMeta) -> Result<(), CassieError> {
    syntax::index(
        metadata.definition_semantics_version,
        &metadata.expressions,
        metadata.predicate.as_deref(),
    )
    .map_err(definition_error)
}

/// Validates persisted view syntax.
///
/// # Errors
/// Returns a definition guard `CassieError` when the syntax is unsupported.
pub fn view(metadata: &ViewMeta) -> Result<(), CassieError> {
    syntax::query(metadata.definition_semantics_version, &metadata.query).map_err(definition_error)
}

/// Validates persisted materialized-projection syntax.
///
/// # Errors
/// Returns a definition guard `CassieError` when the syntax is unsupported.
pub fn projection(metadata: &MaterializedProjectionMeta) -> Result<(), CassieError> {
    syntax::query(metadata.definition_semantics_version, &metadata.query).map_err(definition_error)
}

/// Validates persisted rollup syntax.
///
/// # Errors
/// Returns a definition guard `CassieError` when the syntax is unsupported.
pub fn rollup(metadata: &RollupMeta) -> Result<(), CassieError> {
    let expressions = metadata
        .group_keys
        .iter()
        .chain(
            metadata
                .aggregates
                .iter()
                .map(|aggregate| &aggregate.expression),
        )
        .chain(&metadata.filter_expr)
        .map(String::as_str);
    syntax::rollup(
        metadata.definition_semantics_version,
        &metadata.bucket_expr,
        expressions,
    )
    .map_err(definition_error)
}

#[cfg(test)]
/// Validates a test-encoded persisted expression.
///
/// # Errors
/// Returns a definition guard `CassieError` when the syntax is unsupported.
pub fn encoded_expression(sql: &str) -> Result<(), CassieError> {
    syntax::encoded_expression(sql).map_err(definition_error)
}

#[cfg(test)]
mod tests {
    #[test]
    fn should_reject_scalar_aggregate_modifiers_given_a_persisted_expression_when_definition_admission_runs(
    ) {
        // Arrange
        let cases = ["LOWER(label) FILTER (WHERE TRUE)", "LOWER(DISTINCT label)"];

        // Act
        for sql in cases {
            let expression = crate::parser::parse_expression(sql).expect("function clause syntax");
            let error = super::expression(&expression)
                .expect_err("scalar modifiers cannot enter persisted definitions");

            // Assert
            assert_eq!(error.descriptor().sql_state, "42809");
        }
        let control =
            crate::parser::parse_expression("LOWER(ALL label)").expect("valid ALL control");
        assert!(super::expression(&control).is_ok());
    }
}

#[cfg(test)]
#[path = "definition_guard_window_tests.rs"]
mod window_tests;
