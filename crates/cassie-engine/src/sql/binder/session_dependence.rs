//! Whether an expression can get another value while its row stays the same.
//!
//! A time zone, a `DateStyle` and an `IntervalStyle` decide how dates and times
//! are read, written and converted. `ALTER TYPE` changes the label of an enum
//! and the fields of a composite value. PostgreSQL calls such a conversion
//! stable and keeps it out of indexes, whose keys belong to every session.

use super::typed_constants::is_comparison;
use super::{BinaryOp, DataType, Expr, FunctionCall};
use crate::types::extended::{ExtendedType, TypedOperator};
use crate::types::stored_text::follows_session;
use crate::types::ObjectIdKind;

type TypeOf<'a> = &'a dyn Fn(&Expr) -> Option<DataType>;

/// Whether a session setting can change the value of `expression`, whose
/// constants already have the same value in every session.
pub(super) fn depends_on_session(expression: &Expr, type_of: TypeOf<'_>) -> bool {
    expression.any_descendant_or_self(&mut |expression| is_dependent(expression, type_of))
}

/// Whether what `expression` itself does with its operands depends on a session.
fn is_dependent(expression: &Expr, type_of: TypeOf<'_>) -> bool {
    let converts = |left: &Expr, right: &Expr| have_to_be_converted(left, right, type_of);
    let is_written = |operand: &Expr| type_of(operand).is_some_and(|kind| is_written_by(&kind));
    let is_instant = |operand: &Expr| type_of(operand).is_some_and(|kind| is_instant(&kind));
    match expression {
        Expr::Cast {
            expr, data_type, ..
        } => is_dependent_cast(expr, data_type, type_of),
        Expr::Binary {
            left,
            op: BinaryOp::Quantified { .. },
            right,
        } => match (type_of(left), type_of(right)) {
            (Some(value), Some(DataType::Array(element))) => {
                !is_constant_text(left) && is_converted(&value, &element)
            }
            _ => false,
        },
        Expr::Binary { left, op, right } if is_comparison(op) => converts(left, right),
        Expr::Binary { left, op, right } => match op {
            BinaryOp::Like => is_written(left) || is_written(right),
            BinaryOp::Concat
            | BinaryOp::Typed {
                operator: TypedOperator::Concat,
            } => {
                !matches!(type_of(expression), Some(DataType::Array(_)))
                    && (is_written(left) || is_written(right))
            }
            _ => {
                matches!(
                    op.typed_operator(),
                    Some(TypedOperator::Add | TypedOperator::Sub)
                ) && is_instant(left) != is_instant(right)
            }
        },
        Expr::Like { expr, pattern, .. } => is_written(expr) || is_written(pattern),
        Expr::Between {
            expr, low, high, ..
        } => converts(expr, low) || converts(expr, high),
        Expr::InList { expr, values, .. } => values.iter().any(|value| converts(expr, value)),
        Expr::RowCompare(comparison) => comparison
            .left
            .iter()
            .zip(&comparison.right)
            .any(|(left, right)| converts(left, right)),
        Expr::Case {
            operand,
            branches,
            else_expr,
        } => {
            let results = branches.iter().map(|(_, result)| result);
            let results = results.chain(else_expr.as_deref()).collect::<Vec<_>>();
            is_mixed(&results, type_of)
                || operand
                    .as_deref()
                    .is_some_and(|operand| branches.iter().any(|(when, _)| converts(operand, when)))
        }
        Expr::Function(function) => is_dependent_call(function, type_of),
        _ => false,
    }
}

fn is_dependent_call(function: &FunctionCall, type_of: TypeOf<'_>) -> bool {
    match function.name.to_ascii_lowercase().as_str() {
        "coalesce" => is_mixed(&function.args.iter().collect::<Vec<_>>(), type_of),
        "abs" => false,
        // The other functions that an index accepts take text.
        _ => function
            .args
            .iter()
            .any(|argument| type_of(argument).is_some_and(|kind| is_written_by(&kind))),
    }
}

fn is_dependent_cast(operand: &Expr, target: &DataType, type_of: TypeOf<'_>) -> bool {
    match operand {
        Expr::Null => false,
        // A constant date or time has been fixed, and a label stands for its
        // member. One inside a composite value, and the name of a table, have
        // not been fixed.
        Expr::StringLiteral(_) => {
            let mut element = target.flattened();
            while let DataType::Array(inner) = element {
                element = inner.flattened();
            }
            !follows_session(element) && is_constant_read_by(element)
        }
        _ => match type_of(operand) {
            Some(source) => is_converted(&source, target),
            None => is_read_by(target),
        },
    }
}

/// Whether values of these expressions, which give one result, have to be
/// converted to each other.
fn is_mixed(results: &[&Expr], type_of: TypeOf<'_>) -> bool {
    results.iter().enumerate().any(|(position, left)| {
        results[position + 1..]
            .iter()
            .any(|right| have_to_be_converted(left, right, type_of))
    })
}

/// Whether two values are converted to one type by the rules of a session. A
/// plain text constant takes the type of the other value.
fn have_to_be_converted(left: &Expr, right: &Expr, type_of: TypeOf<'_>) -> bool {
    if is_constant_text(left) || is_constant_text(right) {
        return false;
    }
    match (type_of(left), type_of(right)) {
        (Some(left), Some(right)) => is_converted(&left, &right) || is_converted(&right, &left),
        _ => false,
    }
}

fn is_constant_text(expression: &Expr) -> bool {
    matches!(expression, Expr::StringLiteral(_) | Expr::Null)
}

/// Whether a session decides what a value of type `source` is as a `target`.
fn is_converted(source: &DataType, target: &DataType) -> bool {
    match (source.flattened(), target.flattened()) {
        (DataType::Array(source), DataType::Array(target)) => is_converted(source, target),
        (DataType::Composite(source), DataType::Composite(target)) => source
            .fields
            .iter()
            .zip(&target.fields)
            .any(|(source, target)| is_converted(&source.data_type, &target.data_type)),
        (source, target) if is_text(target) => is_written_by(source),
        (source, target) if is_text(source) => is_read_by(target),
        (source, target) => {
            let has_offset =
                |kind: &DataType| matches!(kind, DataType::Extended(ExtendedType::TimeTz { .. }));
            let is_time = |kind: &DataType| {
                matches!(
                    kind,
                    DataType::Time | DataType::Extended(ExtendedType::Time { .. })
                )
            };
            (is_instant(source) != is_instant(target)
                && follows_session(source)
                && follows_session(target))
                || (is_time(source) && has_offset(target))
        }
    }
}

fn is_text(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::Text | DataType::Varchar { .. } | DataType::Char { .. } | DataType::Name
    )
}

fn is_instant(data_type: &DataType) -> bool {
    matches!(
        data_type.flattened(),
        DataType::Extended(ExtendedType::TimestampTz { .. })
    )
}

/// Whether the text of a value of this type can change. A time has one
/// spelling. A `regclass` is written as the name that its table has now, an
/// enum as its label, and a composite value with the fields of its type.
fn is_written_by(data_type: &DataType) -> bool {
    match data_type.flattened() {
        DataType::Array(element) => is_written_by(element),
        DataType::Enum(_)
        | DataType::Composite(_)
        | DataType::Date
        | DataType::Timestamp
        | DataType::Extended(
            ExtendedType::Date
            | ExtendedType::Timestamp { .. }
            | ExtendedType::TimestampTz { .. }
            | ExtendedType::Interval { .. },
        ) => true,
        DataType::ObjectId(kind) => *kind != ObjectIdKind::Oid,
        _ => false,
    }
}

/// Whether the value that a text stands for can change.
fn is_read_by(data_type: &DataType) -> bool {
    match data_type.flattened() {
        DataType::Array(element) => is_read_by(element),
        DataType::Enum(_) | DataType::Composite(_) => true,
        data_type => is_constant_read_by(data_type),
    }
}

/// Whether sessions can read a constant of this type differently.
fn is_constant_read_by(data_type: &DataType) -> bool {
    match data_type.flattened() {
        DataType::Array(element) => is_constant_read_by(element),
        DataType::Composite(composite) => composite
            .fields
            .iter()
            .any(|field| is_constant_read_by(&field.data_type)),
        DataType::ObjectId(kind) => *kind != ObjectIdKind::Oid,
        data_type => follows_session(data_type),
    }
}
