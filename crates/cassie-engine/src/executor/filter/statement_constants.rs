//! Expressions that have one value for a whole statement.
//!
//! These are the constants of the ordinary evaluator, and also the clocks that
//! do not advance during a statement and what is computed from them.

use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};

use super::{eval_scalar_with_context, EvalContext, Expr, QueryError, Value};

/// Functions the ordinary evaluator does not fold, whose result a statement
/// cannot change.
const STABLE_FUNCTIONS: [&str; 27] = [
    crate::sql::ast::ARRAY_CONSTRUCTOR_FUNCTION,
    "now",
    "transaction_timestamp",
    "statement_timestamp",
    "current_timestamp",
    "localtimestamp",
    "current_date",
    "localtime",
    "current_time",
    "date_trunc",
    "date_bin",
    "date_part",
    "extract",
    "date_add",
    "date_subtract",
    "age",
    "timezone",
    "to_timestamp",
    "to_date",
    "justify_days",
    "justify_hours",
    "justify_interval",
    "make_date",
    "make_time",
    "make_timestamp",
    "make_timestamptz",
    "make_interval",
];

/// The value that `expression` has in every row of a statement. `None` when it
/// reads a row, can vary between rows, or is not known to be constant.
pub(crate) fn statement_constant(
    expression: &Expr,
    parameters: &[Value],
    controls: &QueryExecutionControls,
) -> Result<Option<(Value, QueryMemoryReservation)>, QueryError> {
    let (constant, mut memory) =
        super::constant_scalar_with_parameters(expression, parameters, controls)?;
    if let Some(constant) = constant {
        return Ok(Some((constant.into_value(), memory)));
    }
    if !calls_stable_function(expression) || builds_documents(expression) {
        return Ok(None);
    }
    let mut operands = Vec::new();
    let mut constant = true;
    expression.try_visit_children(|child| {
        if !constant {
            return Ok(());
        }
        match statement_constant(child, parameters, controls)? {
            Some((value, value_memory)) => {
                memory.absorb(value_memory);
                operands.push(value);
            }
            None => constant = false,
        }
        Ok::<_, QueryError>(())
    })?;
    if !constant {
        return Ok(None);
    }
    let mut positions = 0..operands.len();
    let applied = expression
        .map_children(|_| Expr::Param(positions.next().expect("one operand for each child")));
    if is_stable_call(&applied) {
        let value = eval_scalar_with_context(
            &Vec::new(),
            &applied,
            EvalContext {
                params: &operands,
                search_context: None,
                user_functions: &super::HashMap::new(),
                local_args: None,
                session: None,
                exists: None,
                controls: Some(controls),
                memory: None,
                deletion_memory: None,
                results: None,
            },
        )?;
        return Ok(Some((value.into_value(), memory)));
    }
    let (value, value_memory) =
        super::constant_scalar_with_parameters(&applied, &operands, controls)?;
    memory.absorb(value_memory);
    Ok(value.map(|value| (value.into_value(), memory)))
}

/// A `jsonb` array keeps the kind of its elements only when it is evaluated as
/// written, not from the values of its operands.
fn builds_documents(expression: &Expr) -> bool {
    matches!(expression, Expr::Function(call) if super::document_elements::builds_documents(call))
}

fn calls_stable_function(expression: &Expr) -> bool {
    is_stable_call(expression) || expression.any_child(calls_stable_function)
}

fn is_stable_call(expression: &Expr) -> bool {
    let Expr::Function(call) = expression else {
        return false;
    };
    let name = call.name.strip_prefix("pg_catalog.").unwrap_or(&call.name);
    STABLE_FUNCTIONS
        .iter()
        .any(|stable| name.eq_ignore_ascii_case(stable))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::ast::{BinaryOp, FunctionCall};

    fn call(name: &str, args: Vec<Expr>) -> Expr {
        Expr::Function(Box::new(FunctionCall {
            name: name.to_owned(),
            args,
            ..FunctionCall::default()
        }))
    }

    fn constant(expression: &Expr) -> Option<Value> {
        let controls = QueryExecutionControls::from_limits(
            &crate::config::CassieRuntimeLimits::default(),
            std::time::Instant::now(),
        );
        statement_constant(expression, &[], &controls)
            .unwrap()
            .map(|(value, _)| value)
    }

    #[test]
    fn should_fold_the_clock_of_a_statement() {
        // Arrange
        let expression = Expr::Binary {
            left: Box::new(call("now", Vec::new())),
            op: BinaryOp::Gt,
            right: Box::new(call("now", Vec::new())),
        };

        // Act
        let value = constant(&expression);

        // Assert
        assert_eq!(value, Some(Value::Bool(false)));
    }

    #[test]
    fn should_not_fold_what_can_differ_between_rows() {
        // Arrange
        let expressions = [
            Expr::Column("id".to_owned()),
            call("clock_timestamp", Vec::new()),
            call("random", Vec::new()),
            call(
                "date_trunc",
                vec![Expr::Column("unit".to_owned()), call("now", Vec::new())],
            ),
        ];

        // Act
        let values = expressions.map(|expression| constant(&expression));

        // Assert
        assert_eq!(values, [None, None, None, None]);
    }
}
