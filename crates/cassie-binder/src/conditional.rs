//! Conditional expression type policy and typed AST normalization.

use cassie_core::types::{extended::ExtendedType, DataType, ObjectIdKind};
use cassie_sql::ast::{CastIdentity, Expr, FunctionCall};
use cassie_sql::definition_guard::original_operand;

/// A type-policy failure that the engine translates into its public SQL error.
#[derive(Debug, Clone, PartialEq)]
pub enum ConditionalTypeError {
    /// A conditional function has an invalid number of arguments.
    InvalidArgumentCount {
        /// The SQL function name as it appeared in the expression.
        function: String,
    },
    /// A conditional function received a type outside its supported contract.
    UnsupportedArgumentType {
        /// The SQL function name as it appeared in the expression.
        function: String,
    },
    /// Two named enum types cannot be converted to one another.
    EnumTypeMismatch {
        /// The SQL function name as it appeared in the expression.
        function: String,
        /// Source enum type name from the right side of the attempted coercion.
        source: String,
        /// Target enum type name from the accumulated left side.
        target: String,
    },
    /// Two input types have no common type for the operation.
    IncompatibleTypes {
        /// The SQL function name as it appeared in the expression.
        function: String,
        /// The accumulated type from preceding arguments.
        left: DataType,
        /// The current argument type.
        right: DataType,
        /// Whether the operation requires equality semantics (`NULLIF`).
        equality: bool,
    },
}

/// Returns the selected common type for CASE-like inputs.
#[must_use]
pub fn common_case_type(left: DataType, right: DataType) -> Option<DataType> {
    if left == DataType::Null {
        return Some(right);
    }
    if right == DataType::Null {
        return Some(left);
    }
    if left == right {
        return Some(left);
    }
    if let (DataType::Array(left), DataType::Array(right)) = (&left, &right) {
        return common_case_type((**left).clone(), (**right).clone())
            .map(|element| DataType::Array(Box::new(element)));
    }
    if let Some(common) = cassie_core::types::extended::numeric_types::common(&left, &right) {
        return Some(common);
    }
    if let (Some(left), Some(_)) = (unbounded_text(&left), unbounded_text(&right)) {
        return Some(left);
    }
    if is_integer_or_float(&left) && is_integer_or_float(&right) {
        if left == DataType::Float || right == DataType::Float {
            return Some(DataType::Float);
        }
        if left == DataType::BigInt || right == DataType::BigInt {
            return Some(DataType::BigInt);
        }
        if left == DataType::Int || right == DataType::Int {
            return Some(DataType::Int);
        }
        return Some(DataType::SmallInt);
    }
    if let Some(common) = common_temporal(&left, &right) {
        return Some(common);
    }
    common_oid(&left, &right)
}

/// An untyped literal takes the common type without its length, and so does the result.
fn without_length_beside_literal(common: DataType, types: &[DataType]) -> DataType {
    if matches!(common, DataType::Varchar { .. }) && types.contains(&DataType::Null) {
        return DataType::Varchar { length: None };
    }
    common
}

/// An integer converts to `oid` next to one, and so does a name of an object.
fn common_oid(left: &DataType, right: &DataType) -> Option<DataType> {
    let is_oid = |kind: &DataType| *kind == DataType::ObjectId(ObjectIdKind::Oid);
    let converts = |kind: &DataType| {
        matches!(
            kind,
            DataType::SmallInt | DataType::Int | DataType::BigInt | DataType::ObjectId(_)
        )
    };
    ((is_oid(left) && converts(right)) || (is_oid(right) && converts(left)))
        .then_some(DataType::ObjectId(ObjectIdKind::Oid))
}

/// A character type without its length. Each of them converts to each other, so
/// the first one is the common type.
fn unbounded_text(data_type: &DataType) -> Option<DataType> {
    match data_type {
        DataType::Text | DataType::Name => Some(data_type.clone()),
        DataType::Varchar { .. } => Some(DataType::Varchar { length: None }),
        DataType::Char { .. } => Some(DataType::Char { length: None }),
        _ => None,
    }
}

/// Returns whether a function uses conditional expression result typing.
#[must_use]
pub fn is_conditional(name: &str) -> bool {
    ["nullif", "greatest", "least"]
        .iter()
        .any(|candidate| name.eq_ignore_ascii_case(candidate))
}

/// Selects the result type for `GREATEST`, `LEAST`, and `NULLIF` arguments.
///
/// # Errors
///
/// Returns the policy failure for invalid arity, unsupported inputs, or
/// incompatible types. The engine owns conversion into Cassie's SQL errors.
pub fn result_type(name: &str, arguments: &[DataType]) -> Result<DataType, ConditionalTypeError> {
    if (name.eq_ignore_ascii_case("nullif") && arguments.len() != 2) || arguments.is_empty() {
        return Err(ConditionalTypeError::InvalidArgumentCount {
            function: name.to_owned(),
        });
    }
    let mut common = DataType::Null;
    for argument in arguments {
        if !is_supported_conditional_type(argument) {
            return Err(ConditionalTypeError::UnsupportedArgumentType {
                function: name.to_owned(),
            });
        }
        common = common_case_type(common.clone(), argument.clone())
            .ok_or_else(|| incompatible_types(name, &common, argument))?;
    }
    common = without_length_beside_literal(common, arguments);
    // `json` has no equality operator, which `NULLIF` needs.
    if name.eq_ignore_ascii_case("nullif") && common == DataType::Json {
        return Err(incompatible_types(name, &common, &common));
    }
    let result = if name.eq_ignore_ascii_case("nullif")
        && common != DataType::Float
        && !matches!(common, DataType::Extended(ExtendedType::Numeric(_)))
        && !is_temporal_type(&common)
    {
        arguments
            .first()
            .filter(|first| **first != DataType::Null)
            .map_or(common, |first| match first {
                // `varchar` has no comparison of its own.
                DataType::Varchar { .. } => DataType::Text,
                first => first.clone(),
            })
    } else {
        common
    };
    Ok(if result == DataType::Null {
        DataType::Text
    } else {
        result
    })
}

/// Infers argument types only for conditional functions and normalizes the
/// selected floating-point domain with a single pass over the inferred types.
pub fn coerce_function<A>(
    function: &mut FunctionCall<A>,
    mut expression_type: impl FnMut(&Expr<A>) -> Option<DataType>,
) {
    if !is_conditional(&function.name) {
        return;
    }
    let types = function
        .args
        .iter()
        .map(|argument| {
            if matches!(argument, Expr::StringLiteral(_)) {
                DataType::Null
            } else {
                expression_type(argument).unwrap_or(DataType::Null)
            }
        })
        .collect::<Vec<_>>();
    let Ok(result) = result_type(&function.name, &types) else {
        return;
    };
    if result == DataType::Null {
        return;
    }
    let converts_integers = match &result {
        DataType::Extended(ExtendedType::Numeric(_)) => true,
        // `NULLIF` returns its first argument and only compares the second, which
        // a conversion to `real` would round.
        DataType::Extended(ExtendedType::Real) => !function.name.eq_ignore_ascii_case("nullif"),
        _ => false,
    };
    if converts_integers {
        coerce_integer_arguments(function, &types, &result);
    }
    for (argument, data_type) in function.args.iter_mut().zip(types) {
        if matches!(result, DataType::Array(_))
            && data_type != result
            && data_type != DataType::Null
        {
            *argument = Expr::Cast {
                expr: Box::new(std::mem::replace(argument, Expr::Null)),
                data_type: result.clone(),
                source_type: Some(data_type),
                identity: CastIdentity::Scalar,
            };
        } else if is_temporal_type(&result) || matches!(argument, Expr::StringLiteral(_)) {
            *argument = scalar_carrier(std::mem::replace(argument, Expr::Null), &result);
        } else if result == DataType::Float && is_integer_or_float(&data_type) {
            *argument = float_carrier(std::mem::replace(argument, Expr::Null));
        }
    }
}

/// Normalizes COALESCE arguments after domain resolution. An existing lazy
/// anchor bypasses inference, and incompatible arguments stop the type fold.
pub fn coerce_coalesce<A>(
    function: &mut FunctionCall<A>,
    resolved_domains: bool,
    mut expression_type: impl FnMut(&Expr<A>) -> Option<DataType>,
) {
    if !resolved_domains
        || !function.name.eq_ignore_ascii_case("coalesce")
        || has_float_domain(function)
    {
        return;
    }
    let mut result = DataType::Null;
    let mut types = Vec::with_capacity(function.args.len());
    for argument in &function.args {
        let data_type = if matches!(argument, Expr::StringLiteral(_)) {
            DataType::Null
        } else {
            let Some(data_type) = expression_type(argument) else {
                return;
            };
            data_type
        };
        let Some(common) = common_case_type(result, data_type.clone()) else {
            return;
        };
        result = common;
        types.push(data_type);
    }
    result = without_length_beside_literal(result, &types);
    if result == DataType::Float {
        function.args.push(float_carrier(Expr::Null));
    }
    if let DataType::Extended(ExtendedType::Numeric(_) | ExtendedType::Real) = &result {
        coerce_integer_arguments(function, &types, &result);
    }
    if result != DataType::Null {
        for argument in &mut function.args {
            if is_temporal_type(&result) || matches!(argument, Expr::StringLiteral(_)) {
                *argument = scalar_carrier(std::mem::replace(argument, Expr::Null), &result);
            }
        }
    }
}

/// Returns whether a COALESCE AST already carries a lazy FLOAT domain anchor.
#[must_use]
pub fn has_float_domain<A>(function: &FunctionCall<A>) -> bool {
    function.args.last().is_some_and(|argument| {
        matches!(argument, Expr::Cast { expr, data_type: DataType::Float, .. } if matches!(expr.as_ref(), Expr::Null))
            || original_operand(argument).is_some_and(|original| matches!(original, Expr::Null))
    })
}

/// Wraps an expression in the private FLOAT carrier while preserving provenance.
#[must_use]
pub fn float_carrier<A>(operand: Expr<A>) -> Expr<A> {
    if original_operand(&operand).is_some() {
        return operand;
    }
    Expr::Cast {
        expr: Box::new(Expr::Case {
            operand: None,
            branches: Vec::new(),
            else_expr: Some(Box::new(operand)),
        }),
        data_type: DataType::Float,
        source_type: None,
        identity: CastIdentity::Scalar,
    }
}

fn coerce_integer_arguments<A>(
    function: &mut FunctionCall<A>,
    types: &[DataType],
    numeric: &DataType,
) {
    for (argument, data_type) in function.args.iter_mut().zip(types) {
        if matches!(
            data_type,
            DataType::SmallInt | DataType::Int | DataType::BigInt
        ) {
            *argument = Expr::Cast {
                expr: Box::new(std::mem::replace(argument, Expr::Null)),
                data_type: numeric.clone(),
                source_type: None,
                identity: CastIdentity::Scalar,
            };
        }
    }
}

/// Casts an argument to the common type of a conditional function. Binding an
/// expression again leaves the cast as it is, so that the definition of an index
/// and a query have the same expression. A literal gets the cast that `::`
/// writes, which reads a date in the time zone of its session.
fn scalar_carrier<A>(operand: Expr<A>, data_type: &DataType) -> Expr<A> {
    // The common type of a domain and another value is the type under the domain.
    let data_type = data_type.flattened();
    if matches!(&operand, Expr::Cast { data_type: own, .. } if own == data_type) {
        return operand;
    }
    let operand = if matches!(operand, Expr::StringLiteral(_)) {
        operand
    } else {
        Expr::Case {
            operand: None,
            branches: Vec::new(),
            else_expr: Some(Box::new(operand)),
        }
    };
    Expr::Cast {
        expr: Box::new(operand),
        data_type: data_type.clone(),
        source_type: None,
        identity: CastIdentity::Scalar,
    }
}

fn is_integer_or_float(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::SmallInt | DataType::Int | DataType::BigInt | DataType::Float
    )
}

fn is_supported_conditional_type(data_type: &DataType) -> bool {
    !matches!(data_type, DataType::Vector(_))
}

fn is_temporal_type(data_type: &DataType) -> bool {
    matches!(
        data_type.flattened(),
        DataType::Date
            | DataType::Time
            | DataType::Timestamp
            | DataType::Extended(
                ExtendedType::Date
                    | ExtendedType::Time { .. }
                    | ExtendedType::TimeTz { .. }
                    | ExtendedType::Timestamp { .. }
                    | ExtendedType::TimestampTz { .. }
                    | ExtendedType::Interval { .. }
            )
    )
}

fn common_temporal(left: &DataType, right: &DataType) -> Option<DataType> {
    use ExtendedType::{Date, Time, TimeTz, Timestamp, TimestampTz};

    let kind = |data_type: &DataType| match data_type.flattened() {
        DataType::Date | DataType::Extended(Date) => Some(Date),
        DataType::Time | DataType::Extended(Time { .. }) => Some(Time { precision: None }),
        DataType::Extended(TimeTz { .. }) => Some(TimeTz { precision: None }),
        DataType::Timestamp | DataType::Extended(Timestamp { .. }) => {
            Some(Timestamp { precision: None })
        }
        DataType::Extended(TimestampTz { .. }) => Some(TimestampTz { precision: None }),
        _ => None,
    };
    let (left, right) = (kind(left)?, kind(right)?);
    let rank = |kind: ExtendedType| match kind {
        Date => Some((0, 0)),
        Timestamp { .. } => Some((0, 1)),
        TimestampTz { .. } => Some((0, 2)),
        Time { .. } => Some((1, 0)),
        TimeTz { .. } => Some((1, 1)),
        _ => None,
    };
    let (left_family, left_rank) = rank(left)?;
    let (right_family, right_rank) = rank(right)?;
    if left_family != right_family {
        return None;
    }
    Some(match if left_rank >= right_rank { left } else { right } {
        Date => DataType::Date,
        Time { .. } => DataType::Time,
        Timestamp { .. } => DataType::Timestamp,
        kind => DataType::Extended(kind),
    })
}

fn incompatible_types(name: &str, left: &DataType, right: &DataType) -> ConditionalTypeError {
    if let (DataType::Enum(left), DataType::Enum(right)) = (left, right) {
        if !name.eq_ignore_ascii_case("nullif") {
            return ConditionalTypeError::EnumTypeMismatch {
                function: name.to_owned(),
                source: right.name.clone(),
                target: left.name.clone(),
            };
        }
    }
    ConditionalTypeError::IncompatibleTypes {
        function: name.to_owned(),
        left: left.clone(),
        right: right.clone(),
        equality: name.eq_ignore_ascii_case("nullif"),
    }
}

#[cfg(test)]
#[path = "conditional_tests.rs"]
mod tests;
