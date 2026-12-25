//! Resolve bpchar comparison coercions without discarding projected padding.
use super::coalesce_results::ResultTypes;
use crate::executor::filter::temporal::arrays;
use crate::sql::ast::{BinaryOp, CastIdentity, Expr, FunctionCall};
use crate::types::extended::TypedOperator;
use crate::types::DataType;

pub(super) fn qualify(op: &BinaryOp, left: &mut Expr, right: &mut Expr, types: &ResultTypes) {
    if !compares(op) {
        return;
    }
    let left_type = types.expression_type(left);
    let right_type = types.expression_type(right);
    if !matches!(left_type, Some(DataType::Char { .. }))
        && !matches!(right_type, Some(DataType::Char { .. }))
    {
        return;
    }
    // A typed TEXT operand selects text comparison: its blanks stay significant.
    // Unknown literals and VARCHAR use the bpchar signature and ignore blanks.
    let text = matches!(left_type, Some(DataType::Text)) && !matches!(left, Expr::StringLiteral(_))
        || matches!(right_type, Some(DataType::Text)) && !matches!(right, Expr::StringLiteral(_));
    canonicalize(left, left_type.as_ref(), text);
    canonicalize(right, right_type.as_ref(), text);
}

const fn compares(op: &BinaryOp) -> bool {
    matches!(
        op,
        BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::IsDistinctFrom
            | BinaryOp::IsNotDistinctFrom
            | BinaryOp::Lt
            | BinaryOp::Lte
            | BinaryOp::Gt
            | BinaryOp::Gte
    )
}

/// Compares the elements of `CHAR` arrays, which are padded, without their
/// trailing blanks, by the same rule.
pub(super) fn qualify_arrays(
    op: &BinaryOp,
    left: &mut Expr,
    right: &mut Expr,
    types: &ResultTypes,
) {
    let is_quantified =
        matches!(op, BinaryOp::Quantified { comparison, .. } if compares(comparison));
    let searches = matches!(
        op.typed_operator(),
        Some(
            TypedOperator::ContainsOrEqual
                | TypedOperator::ContainedOrEqual
                | TypedOperator::Overlap
        )
    );
    if !is_quantified && !searches && !compares(op) {
        return;
    }
    let left_type = types.expression_type(left);
    let right_type = types.expression_type(right);
    if is_quantified && is_padded_array(right_type.as_ref()) {
        search_value(left, left_type.as_ref());
    }
    without_blanks(left, left_type);
    without_blanks(right, right_type);
}

/// [`qualify_arrays`] for the functions that search an array.
pub(super) fn qualify_search(function: &mut FunctionCall, types: &ResultTypes) {
    let name = function.name.rsplit('.').next().unwrap_or(&function.name);
    if !["array_position", "array_positions"]
        .iter()
        .any(|search| name.eq_ignore_ascii_case(search))
    {
        return;
    }
    let [array, value, ..] = function.args.as_mut_slice() else {
        return;
    };
    let array_type = types.expression_type(array);
    if is_padded_array(array_type.as_ref()) {
        // The array decides the type here, so a TEXT value is a CHAR too.
        let value_type = match types.expression_type(value) {
            Some(DataType::Text) => Some(DataType::Varchar { length: None }),
            other => other,
        };
        canonicalize(value, value_type.as_ref(), false);
        without_blanks(array, array_type);
    }
}

/// Converts a value that an operator compares with the elements of a `CHAR` array.
fn search_value(value: &mut Expr, value_type: Option<&DataType>) {
    let text =
        matches!(value_type, Some(DataType::Text)) && !matches!(value, Expr::StringLiteral(_));
    canonicalize(value, value_type, text);
}

fn is_padded_array(kind: Option<&DataType>) -> bool {
    kind.and_then(arrays::element)
        .is_some_and(|element| matches!(element.flattened(), DataType::Char { .. }))
}

fn without_blanks(array: &mut Expr, array_type: Option<DataType>) {
    if !is_padded_array(array_type.as_ref()) {
        return;
    }
    *array = Expr::Cast {
        expr: Box::new(std::mem::replace(array, Expr::Null)),
        data_type: DataType::Array(Box::new(DataType::Text)),
        source_type: array_type,
        identity: CastIdentity::Scalar,
    };
}

/// Whether `left = ANY (SELECT right)` compares as `CHAR`, by the same rule.
pub(super) fn ignores_blanks(left: &Expr, left_type: Option<&DataType>, right: &DataType) -> bool {
    let character = |kind: &DataType| matches!(kind, DataType::Char { .. });
    let text = matches!(left_type, Some(DataType::Text)) && !matches!(left, Expr::StringLiteral(_))
        || matches!(right, DataType::Text);
    !text && (left_type.is_some_and(character) || character(right))
}

fn canonicalize(expr: &mut Expr, data_type: Option<&DataType>, text: bool) {
    let character = matches!(data_type, Some(DataType::Char { .. }));
    let coerced = !text
        && (matches!(data_type, Some(DataType::Varchar { .. }))
            || matches!(expr, Expr::StringLiteral(_)));
    if !character && !coerced {
        return;
    }
    let mut value = std::mem::replace(expr, Expr::Null);
    if coerced {
        value = Expr::Cast {
            expr: Box::new(value),
            data_type: DataType::Char { length: None },
            source_type: data_type.cloned(),
            identity: CastIdentity::Scalar,
        };
    }
    *expr = Expr::Cast {
        expr: Box::new(value),
        data_type: DataType::Text,
        source_type: Some(DataType::Char { length: None }),
        identity: CastIdentity::Scalar,
    };
}
