//! The cast of a value that is assigned to a character column.
//!
//! `PostgreSQL` assigns a value of any type to a character column through its
//! output function, so the column stores what `value::text` gives. The cast is
//! written here, where the type of the expression is known. A selected column
//! has no cast here, since `ORDER BY` of its query would sort the text; its
//! value is converted when it is written.

use super::coalesce_results::ResultTypes;
use crate::sql::ast::{CastIdentity, Expr};
use crate::types::extended::ExtendedType;
use crate::types::DataType;

/// Casts an expression assigned to a column of `target` to text when the value
/// of its type is not stored as that text.
pub(super) fn assignment(expression: &mut Expr, types: &ResultTypes, target: &DataType) {
    let target = target.flattened();
    // A parameter keeps the type that the client or its column gives it.
    if !is_character(target)
        || matches!(expression, Expr::Param(_))
        || expression.is_default_assignment()
    {
        return;
    }
    let Some(source) = types
        .expression_type(expression)
        .map(|source| source.flattened().clone())
        .filter(|source| converts(source, target))
    else {
        return;
    };
    *expression = Expr::Cast {
        expr: Box::new(std::mem::replace(expression, Expr::Null)),
        data_type: if *target == DataType::Name && source == DataType::Boolean {
            DataType::Name
        } else {
            DataType::Text
        },
        source_type: Some(source),
        identity: CastIdentity::Scalar,
    };
}

/// Whether a column of the type `target` stores text.
pub(super) fn is_character(target: &DataType) -> bool {
    matches!(
        target.flattened(),
        DataType::Name | DataType::Text | DataType::Char { .. } | DataType::Varchar { .. }
    )
}

pub(super) fn converts(source: &DataType, target: &DataType) -> bool {
    match source {
        DataType::SmallInt
        | DataType::Int
        | DataType::BigInt
        | DataType::Float
        | DataType::Boolean
        | DataType::ObjectId(_)
        | DataType::Date
        | DataType::Time
        | DataType::Timestamp
        | DataType::Array(_)
        | DataType::Json
        | DataType::Jsonb
        | DataType::Composite(_) => true,
        DataType::Extended(kind) => matches!(
            kind,
            ExtendedType::Date
                | ExtendedType::Time { .. }
                | ExtendedType::TimeTz { .. }
                | ExtendedType::Timestamp { .. }
                | ExtendedType::TimestampTz { .. }
                | ExtendedType::Interval { .. }
        ),
        // A blank-padded value loses its blanks in `text` and `varchar`.
        DataType::Char { .. } => matches!(target, DataType::Text | DataType::Varchar { .. }),
        _ => false,
    }
}
