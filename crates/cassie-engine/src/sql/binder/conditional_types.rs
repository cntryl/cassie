//! Engine adapters for conditional type selection and AST normalization.
use super::coalesce_results::ResultTypes;
use super::{DataType, Expr, FunctionCall, SelectItem};
use cassie_runtime::CassieError;

use cassie_binder::conditional::is_conditional;

pub(super) fn result_type(name: &str, arguments: &[DataType]) -> Result<DataType, CassieError> {
    cassie_binder::conditional::result_type(name, arguments).map_err(to_cassie_error)
}

fn to_cassie_error(error: cassie_binder::conditional::ConditionalTypeError) -> CassieError {
    use cassie_binder::conditional::ConditionalTypeError as PolicyError;

    match error {
        PolicyError::InvalidArgumentCount { function } => {
            CassieError::Planner(format!("invalid {function} argument count"))
        }
        PolicyError::UnsupportedArgumentType { function } => CassieError::Unsupported(format!(
            "{function} argument type is outside the selected conditional expression contract"
        )),
        PolicyError::EnumTypeMismatch {
            function,
            source,
            target,
        } => cassie_runtime::DiagnosticError::new(
            "42846",
            format!(
                "{} could not convert type {source} to {target}",
                function.to_ascii_uppercase()
            ),
        )
        .into(),
        PolicyError::IncompatibleTypes {
            function,
            left,
            right,
            equality,
        } => {
            let left = super::values::pg_name(&left);
            let right = super::values::pg_name(&right);
            let message = if equality {
                format!("operator does not exist: {left} = {right}")
            } else {
                format!(
                    "{} types {left} and {right} cannot be matched",
                    function.to_ascii_uppercase()
                )
            };
            CassieError::Execution(message)
        }
    }
}

pub(super) fn validate_expression(expr: &Expr, types: &ResultTypes) -> Result<(), CassieError> {
    if !contains_expression(expr) {
        return Ok(());
    }
    expr.try_visit_children(|child| validate_expression(child, types))?;
    if let Expr::Function(function) = expr {
        validate_function_type(function, types)?;
    }
    Ok(())
}

fn validate_function_type(function: &FunctionCall, types: &ResultTypes) -> Result<(), CassieError> {
    if is_conditional(&function.name) {
        let arguments = function
            .args
            .iter()
            .map(|arg| conditional_type(arg, types))
            .collect::<Vec<_>>();
        result_type(&function.name, &arguments)?;
    }
    Ok(())
}

pub(super) fn validate_item(item: &SelectItem, types: &ResultTypes) -> Result<(), CassieError> {
    match item {
        SelectItem::Function { function, .. } => {
            for arg in function.expressions() {
                validate_expression(arg, types)?;
            }
            validate_function_type(function, types)?;
        }
        SelectItem::Expr { expr, .. } => validate_expression(expr, types)?,
        SelectItem::WindowFunction { function, .. } => {
            for expr in function
                .args
                .iter()
                .chain(function.filter.as_deref())
                .chain(&function.partition_by)
                .chain(function.order_by.iter().map(|order| &order.expr))
            {
                validate_expression(expr, types)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn coerce_expression(expr: &mut Expr, types: &ResultTypes) {
    if !contains_expression(expr) {
        return;
    }
    let mut rewritten = expr.map_children(|child| {
        let mut child = child.clone();
        coerce_expression(&mut child, types);
        child
    });
    if let Expr::Function(function) = &mut rewritten {
        coerce_function(function, types);
        if let Some(checked) = range_checked(function, types) {
            rewritten = checked;
        }
    }
    *expr = rewritten;
}

pub(super) fn coerce_function(function: &mut FunctionCall, types: &ResultTypes) {
    cassie_binder::conditional::coerce_function(function, |argument| {
        if matches!(argument, Expr::StringLiteral(_)) {
            Some(DataType::Null)
        } else {
            types.expression_type(argument)
        }
    });
}

/// `lcm` of two small integers can leave their range. The values do not carry their width, so a
/// cast checks it.
fn range_checked(function: &FunctionCall, types: &ResultTypes) -> Option<Expr> {
    if !is_lcm(function) {
        return None;
    }
    let arguments = function
        .args
        .iter()
        .map(|argument| types.expression_type(argument))
        .collect::<Option<Vec<_>>>()?;
    let result = crate::sql::functions::math::result_type(
        crate::sql::functions::math::MathFunction::Lcm,
        &arguments,
    );
    matches!(result, DataType::SmallInt | DataType::Int).then(|| Expr::Cast {
        expr: Box::new(Expr::Function(Box::new(function.clone()))),
        data_type: result,
        source_type: Some(DataType::BigInt),
        identity: crate::sql::ast::CastIdentity::Scalar,
    })
}

pub(super) fn is_lcm(function: &FunctionCall) -> bool {
    crate::sql::functions::function(&function.name).is_some_and(|metadata| {
        metadata.id
            == crate::sql::functions::FunctionId::Math(
                crate::sql::functions::math::MathFunction::Lcm,
            )
    })
}

/// The type of an argument. A quoted literal has none and takes that of the others.
pub(super) fn conditional_type(expr: &Expr, types: &ResultTypes) -> DataType {
    if matches!(expr, Expr::StringLiteral(_)) {
        DataType::Null
    } else {
        types.expression_type(expr).unwrap_or(DataType::Null)
    }
}

pub(super) fn coerce_item(item: &mut SelectItem, types: &ResultTypes) {
    match item {
        SelectItem::Function { function, alias } => {
            function
                .args
                .iter_mut()
                .for_each(|arg| coerce_expression(arg, types));
            coerce_function(function, types);
            if let Some(expr) = range_checked(function, types) {
                let alias = alias.take().or_else(|| Some(function.name.clone()));
                *item = SelectItem::Expr { expr, alias };
            }
        }
        SelectItem::Expr { expr, .. } => coerce_expression(expr, types),
        SelectItem::WindowFunction { function, .. } => {
            function
                .args
                .iter_mut()
                .chain(function.filter.as_deref_mut())
                .chain(&mut function.partition_by)
                .chain(function.order_by.iter_mut().map(|order| &mut order.expr))
                .for_each(|expr| coerce_expression(expr, types));
        }
        _ => {}
    }
}

fn contains_expression(expr: &Expr) -> bool {
    matches!(expr, Expr::Function(function) if is_conditional(&function.name) || is_lcm(function))
        || expr.any_child(contains_expression)
}
