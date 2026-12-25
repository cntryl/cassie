//! Validate window calls without duplicating a paired aggregate's FILTER.
use super::SqlError;
use crate::ast::{AggregateQuantifier, Expr, FunctionCall};

pub(super) fn prepare(mut function: FunctionCall) -> Result<FunctionCall, SqlError> {
    let name = function.name.to_ascii_lowercase();
    if name == "grouping" {
        return Err(SqlError::syntax("OVER is not supported on GROUPING".into()));
    }
    let local = name.strip_prefix("pg_catalog.").unwrap_or(&name);
    let aggregate = crate::registry::functions::aggregate_window_function(&name).is_some();
    if aggregate {
        if function.is_distinct() || !function.order_by.is_empty() {
            return Err(SqlError::unsupported(
                "DISTINCT and aggregate-local ORDER BY are not supported on window aggregates"
                    .into(),
            ));
        }
        if local == "count"
            && matches!(function.args.as_slice(), [Expr::Column(name)] if name == "*")
        {
            function.args = vec![Expr::IntegerLiteral(1)];
        }
        function.quantifier = AggregateQuantifier::Default;
    } else if function.has_modifiers() {
        return Err(SqlError::unsupported(
            "aggregate modifiers on window functions are not yet supported".into(),
        ));
    }
    validate_window_function(&function, local, aggregate)?;
    Ok(function)
}

/// PostgreSQL knows the function but it takes no `OVER`, or knows none.
fn not_a_window_function(name: &str) -> SqlError {
    if crate::registry::functions::function(name).is_some() {
        return SqlError::diagnostic(
            "42809",
            format!(
                "OVER specified, but {name} is not a window function nor an aggregate function"
            ),
        );
    }
    SqlError::diagnostic("42883", format!("unsupported window function '{name}'"))
}

fn validate_window_function(
    function: &FunctionCall,
    function_name: &str,
    aggregate_window: bool,
) -> Result<(), SqlError> {
    let registered_window_function: Option<&crate::registry::functions::WindowFunction> =
        crate::registry::functions::window_function(function_name);
    if !matches!(
        function_name,
        "row_number"
            | "rank"
            | "dense_rank"
            | "percent_rank"
            | "cume_dist"
            | "ntile"
            | "lag"
            | "lead"
            | "first_value"
            | "last_value"
            | "nth_value"
            | "count"
            | "sum"
            | "bool_and"
            | "bool_or"
            | "var_pop"
            | "var_samp"
            | "variance"
            | "stddev_pop"
            | "stddev_samp"
            | "stddev"
    ) && !aggregate_window
        && registered_window_function.is_none()
    {
        return Err(not_a_window_function(&function.name));
    }
    if matches!(
        function_name,
        "row_number" | "rank" | "dense_rank" | "percent_rank" | "cume_dist"
    ) && !function.args.is_empty()
    {
        return Err(SqlError::new(format!(
            "{} window function expects no args",
            function.name
        )));
    }
    if function_name == "ntile" && function.args.len() != 1 {
        return Err(SqlError::new(
            "ntile window function expects one arg".into(),
        ));
    }
    if matches!(function_name, "first_value" | "last_value") && function.args.len() != 1 {
        return Err(SqlError::new(format!(
            "{} window function expects one arg",
            function.name
        )));
    }
    if let Some(metadata) = registered_window_function {
        if !metadata.arity.matches(function.args.len()) {
            let expected = match metadata.id {
                crate::registry::functions::FunctionId::Lag
                | crate::registry::functions::FunctionId::Lead => "one to three args",
                crate::registry::functions::FunctionId::NthValue => "two args",
                _ => unreachable!("only registered value window functions use this path"),
            };
            return Err(SqlError::new(format!(
                "{} window function expects {expected}",
                function.name
            )));
        }
    }
    if aggregate_window {
        let metadata = crate::registry::functions::aggregate_window_function(&function.name)
            .expect("registered window aggregate");
        if !metadata.arity.matches(function.args.len())
            || function
                .args
                .iter()
                .any(|argument| matches!(argument, Expr::Column(name) if name == "*"))
        {
            return Err(SqlError::undefined_function(format!(
                "function {}(...) does not exist",
                function.name
            )));
        }
    }
    Ok(())
}
