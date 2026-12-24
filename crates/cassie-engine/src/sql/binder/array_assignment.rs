//! An array that is assigned to a column of another type.
//!
//! `PostgreSQL` converts each element as it converts a single value of its type:
//! any type to text, and a number to another kind of number. Other types have no
//! such conversion, and the assignment is refused. Arrays of dates and times that
//! are assigned to each other have their casts in `temporal_arrays`.

use super::coalesce_results::ResultTypes;
use super::text_assignment::{converts, is_character};
use crate::executor::filter::temporal::arrays;
use crate::sql::ast::{CastIdentity, Expr, ARRAY_CONSTRUCTOR_FUNCTION};
use crate::types::extended::ExtendedType;
use crate::types::DataType;
use cassie_runtime::{CassieError, DiagnosticError};

/// Casts an expression assigned to a column of `target` when it is an array whose
/// elements are converted.
///
/// # Errors
///
/// Returns `42804` when the elements have no conversion to those of the column.
pub(super) fn assignment(
    expression: &mut Expr,
    types: &ResultTypes,
    target: &DataType,
) -> Result<(), CassieError> {
    // A parameter keeps the type that the client or its column gives it.
    if arrays::element(target).is_none()
        || matches!(expression, Expr::Param(_))
        || expression.is_default_assignment()
    {
        return Ok(());
    }
    let Some(source) = types.expression_type(expression) else {
        return Ok(());
    };
    if let Some(data_type) = conversion(&source, target, is_declared(expression))? {
        *expression = Expr::Cast {
            expr: Box::new(std::mem::replace(expression, Expr::Null)),
            data_type,
            source_type: Some(source),
            identity: CastIdentity::Scalar,
        };
    }
    Ok(())
}

/// Whether a column of the type `target` may need a conversion of an array.
pub(super) fn receives(target: &DataType) -> bool {
    arrays::element(target).is_some() || is_character(target)
}

/// The type that an array of the type `source` is cast to for a column of
/// `target`. `None` when it is stored as it is, or is not an array.
///
/// # Errors
///
/// Returns `42804` when the elements have no conversion to those of the column.
/// Elements that are text only for want of a type are left to the column, which
/// `is_declared` tells.
pub(super) fn conversion(
    source: &DataType,
    target: &DataType,
    is_declared: bool,
) -> Result<Option<DataType>, CassieError> {
    let Some(from) = arrays::element(source).map(DataType::flattened) else {
        return Ok(None);
    };
    let Some(to) = arrays::element(target).map(DataType::flattened) else {
        return Ok(is_character(target).then_some(DataType::Text));
    };
    if is_character(to) {
        // The length of the column is checked where the value is stored.
        let is_converted = matches!(from, DataType::Enum(_)) || converts(from, to);
        return Ok(is_converted.then(|| DataType::Array(Box::new(DataType::Text))));
    }
    if arrays::converts(source, target) {
        return Ok(Some(target.flattened().clone()));
    }
    let (Some(given), Some(wanted)) = (Family::of(from), Family::of(to)) else {
        return Ok(None);
    };
    if given == wanted {
        // An integer is stored in any number column with its own value.
        let is_converted = given == Family::Number && !is_integer(from) && !is_same_kind(from, to);
        return Ok(is_converted.then(|| DataType::Array(Box::new(to.clone()))));
    }
    if given == Family::Character && !is_declared {
        return Ok(None);
    }
    Err(DiagnosticError::new(
        "42804",
        format!(
            "column is of type {} but expression is of type {}",
            super::values::pg_name(target),
            super::values::pg_name(source)
        ),
    )
    .with_hint("You will need to rewrite or cast the expression.")
    .into())
}

/// Whether the elements of an array have the type that their columns or casts
/// declare, and are not text only because they are literals.
pub(super) fn is_declared(expression: &Expr) -> bool {
    match expression {
        Expr::Column(_) => true,
        Expr::Cast { expr, .. } => !matches!(
            expr.as_ref(),
            Expr::StringLiteral(_) | Expr::Null | Expr::Param(_)
        ),
        Expr::Function(function) => {
            function
                .name
                .eq_ignore_ascii_case(ARRAY_CONSTRUCTOR_FUNCTION)
                && function.args.iter().any(is_declared)
        }
        _ => false,
    }
}

/// Types whose values are assigned to each other.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Number,
    Character,
    Json,
    Boolean,
    Uuid,
    Bytes,
    Enum,
    Temporal,
}

impl Family {
    fn of(kind: &DataType) -> Option<Self> {
        Some(match kind {
            DataType::SmallInt
            | DataType::Int
            | DataType::BigInt
            | DataType::Float
            | DataType::Extended(ExtendedType::Real | ExtendedType::Numeric(_)) => Self::Number,
            kind if is_character(kind) => Self::Character,
            kind if kind.is_json() => Self::Json,
            DataType::Boolean => Self::Boolean,
            DataType::Uuid => Self::Uuid,
            DataType::Bytea => Self::Bytes,
            DataType::Enum(_) => Self::Enum,
            DataType::Extended(ExtendedType::Interval { .. }) => Self::Temporal,
            kind if arrays::kind(kind).is_some() => Self::Temporal,
            _ => return None,
        })
    }
}

const fn is_integer(kind: &DataType) -> bool {
    matches!(kind, DataType::SmallInt | DataType::Int | DataType::BigInt)
}

/// Whether two number types differ at most in precision and scale, which the
/// column applies to the value it stores.
fn is_same_kind(from: &DataType, to: &DataType) -> bool {
    let is_numeric = |kind| matches!(kind, &DataType::Extended(ExtendedType::Numeric(_)));
    from == to || (is_numeric(from) && is_numeric(to))
}
