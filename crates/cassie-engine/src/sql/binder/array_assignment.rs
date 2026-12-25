//! An array that is assigned to a column of another type.
//!
//! `PostgreSQL` converts each element as it converts a single value of its type:
//! any type to text, and a number to another kind of number. Other types have no
//! such conversion, and the assignment is refused. Arrays of dates and times that
//! are assigned to each other have their casts in `temporal_arrays`.

use super::coalesce_results::ResultTypes;
use super::text_assignment::{converts, is_character};
use crate::executor::filter::temporal::arrays;
use crate::sql::ast::{
    ArraySubscript, CastIdentity, Expr, QuerySource, UpdateTarget, ARRAY_CONSTRUCTOR_FUNCTION,
};
use crate::types::extended::ExtendedType;
use crate::types::{DataType, IntegerWidth};
use cassie_runtime::{CassieError, DiagnosticError};

/// An indexed assignment takes an element. A slice takes the whole array type,
/// and subscripting a JSONB field still takes JSONB.
pub(super) fn destination<'a>(
    column: &'a DataType,
    targets: &[UpdateTarget],
    index: usize,
) -> &'a DataType {
    let DataType::Array(element) = column else {
        return column;
    };
    let indexed = targets.iter().any(|target| {
        target.assignment_index == index
            && target
                .subscripts
                .iter()
                .all(|subscript| matches!(subscript, ArraySubscript::Index(_)))
    });
    if indexed {
        element
    } else {
        column
    }
}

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
    if !receives(target)
        || matches!(expression, Expr::Param(_))
        || expression.is_default_assignment()
    {
        return Ok(());
    }
    let Some(source) = types.expression_type(expression) else {
        return Ok(());
    };
    let is_certain = types.reads_relations() && is_declared(expression);
    let converted = conversion(&source, target, is_certain)?;
    // What a character column stores is cast by `text_assignment`.
    if let Some(data_type) = converted.filter(|_| !is_character(target)) {
        *expression = Expr::Cast {
            expr: Box::new(std::mem::replace(expression, Expr::Null)),
            data_type,
            source_type: Some(source),
            identity: CastIdentity::Scalar,
        };
    }
    Ok(())
}

/// Whether a column of the type `target` may need a conversion.
pub(super) fn receives(target: &DataType) -> bool {
    arrays::element(target).is_some() || is_character(target)
}

/// The type that a value of the type `source` is cast to for a column of
/// `target`. `None` when it is stored as it is. A value that is not an array has
/// one only when nothing else than its type tells its text: the name of an object,
/// or a `char` of any length, whose blanks `text` does not keep.
///
/// # Errors
///
/// Returns `42804` when the elements have no conversion to those of the column,
/// and `22P02` for an array of objects such as `regtype[]`, whose names the text
/// of an array does not have.
/// Elements that are text only for want of a type are left to the column, which
/// `is_declared` tells.
pub(super) fn conversion(
    source: &DataType,
    target: &DataType,
    is_declared: bool,
) -> Result<Option<DataType>, CassieError> {
    let Some(from) = arrays::element(source).map(DataType::flattened) else {
        let source = source.flattened();
        let is_padded = *source == DataType::Char { length: None }
            && !matches!(target.flattened(), DataType::Char { .. });
        let is_converted = (names_object(source) || is_padded) && is_character(target);
        return Ok(is_converted.then_some(DataType::Text));
    };
    if names_object(from) && is_character(arrays::element(target).unwrap_or(target)) {
        return Err(DiagnosticError::new(
            "22P02",
            format!(
                "a value of type {} cannot be stored in a column of type {}",
                super::values::pg_name(source),
                super::values::pg_name(target)
            ),
        )
        .into());
    }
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
        // An integer keeps its value unless the destination has a narrower range.
        let narrows = IntegerWidth::from_data_type(from)
            .zip(IntegerWidth::from_data_type(to))
            .is_some_and(|(source, target)| source > target);
        let is_converted =
            given == Family::Number && (narrows || !is_integer(from) && !is_same_kind(from, to));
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

/// Whether the elements of an array have the type that their columns declare, and
/// are not text only for want of a type. The columns must be those of stored
/// relations, which `reads_relations` tells. A cast can be one that the binder
/// added.
pub(super) fn is_declared(expression: &Expr) -> bool {
    match expression {
        Expr::Column(_) => true,
        Expr::Cast { expr, .. } => is_declared(expr),
        Expr::Function(function) => {
            function
                .name
                .eq_ignore_ascii_case(ARRAY_CONSTRUCTOR_FUNCTION)
                && function.args.iter().any(is_declared)
        }
        _ => false,
    }
}

/// Whether `source` reads only stored relations. `is_query` tells the name of a
/// `WITH` query.
pub(super) fn reads_relations(source: &QuerySource, is_query: &dyn Fn(&str) -> bool) -> bool {
    match source {
        QuerySource::Collection(name) => {
            !crate::sql::cte_identity::reference_name(name).is_some_and(is_query)
        }
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            reads_relations(source, is_query)
        }
        QuerySource::Join { left, right, .. } => {
            reads_relations(left, is_query) && reads_relations(right, is_query)
        }
        QuerySource::SingleRow => true,
        QuerySource::Cte(_)
        | QuerySource::Subquery { .. }
        | QuerySource::TableFunction { .. }
        | QuerySource::Values { .. } => false,
    }
}

/// Whether a value of the type `kind` is the number of an object, such as a
/// `regtype`, and is written as its name.
fn names_object(kind: &DataType) -> bool {
    matches!(kind, DataType::ObjectId(kind) if kind.is_alias())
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
