//! A cast of `ARRAY[...]` to an integer array casts its elements, as
//! `PostgreSQL` does. A `numeric` element is rounded as `numeric`, half away
//! from zero, and not first read as the `double precision` of its neighbours.

use super::coalesce_results::ResultTypes;
use crate::sql::ast::{CastIdentity, Expr, ARRAY_CONSTRUCTOR_FUNCTION};
use crate::types::{extended::ExtendedType, DataType};

/// Casts each `numeric` or quoted element of the constructor `expr` to the
/// element type of the integer array `target`.
pub(super) fn push_down(expr: &mut Expr, target: &DataType, types: &ResultTypes) {
    let DataType::Array(element) = target else {
        return;
    };
    let mut element: &DataType = element;
    while let DataType::Array(inner) = element {
        element = inner;
    }
    if matches!(
        element.flattened(),
        DataType::SmallInt | DataType::Int | DataType::BigInt
    ) {
        cast_numeric_elements(expr, element, types);
    }
}

fn cast_numeric_elements(expr: &mut Expr, element: &DataType, types: &ResultTypes) {
    let Expr::Function(function) = expr else {
        return;
    };
    if function.name != ARRAY_CONSTRUCTOR_FUNCTION {
        return;
    }
    for argument in &mut function.args {
        if matches!(argument, Expr::Function(inner) if inner.name == ARRAY_CONSTRUCTOR_FUNCTION) {
            cast_numeric_elements(argument, element, types);
        } else if matches!(argument, Expr::StringLiteral(_))
            || matches!(
                types.expression_type(argument),
                Some(DataType::Extended(ExtendedType::Numeric(_)))
            )
        {
            // A quoted literal is cast too: beside the cast elements it would
            // no longer be converted with the array.
            let original = std::mem::replace(argument, Expr::Null);
            *argument = Expr::Cast {
                expr: Box::new(original),
                data_type: element.clone(),
                source_type: None,
                identity: CastIdentity::Scalar,
            };
        }
    }
}
