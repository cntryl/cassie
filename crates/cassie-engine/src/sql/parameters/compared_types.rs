//! The type PostgreSQL gives an undeclared parameter that is compared with a value, and the
//! comparisons of a write. Queries apply the same types in the occurrence fold.

use super::calculation_types::calculated_type;
use super::inference::{
    infer_parameter_type_from_expected_expr, infer_parameter_type_oids_expr,
    record_operand_parameter_demand,
};
use super::ParameterInference;
use crate::sql::functions::FunctionId;
use crate::sql::{ast, binder, column_expr_type, FieldTypeMap};
use crate::types::extended::{ExtendedType, TypedOperator};
use crate::types::{DataType, ObjectIdKind};

/// PostgreSQL has no comparison of its own for `varchar`, `cidr` or a `reg*` type, so a
/// parameter beside one of them is `text`, `inet` or `oid`.
pub(super) fn compared_type(data_type: &DataType) -> DataType {
    match data_type.flattened() {
        DataType::Varchar { .. } => DataType::Text,
        DataType::Extended(ExtendedType::Cidr) => DataType::Extended(ExtendedType::Inet),
        DataType::ObjectId(kind) if kind.is_alias() => DataType::ObjectId(ObjectIdKind::Oid),
        other => other.clone(),
    }
}

/// [`compared_type`] by type identity. A catalog type, such as an enum, is compared as itself.
pub(super) fn compared_oid(oid: i32) -> i32 {
    let Some(data_type) = binder::parameter_data_type_for_oid(oid) else {
        return oid;
    };
    let compared = compared_type(&data_type);
    if compared == data_type {
        oid
    } else {
        type_oid(&compared)
    }
}

/// The type of a parameter in a list of values beside an operand of type `oid`, which is the
/// operand's own type. A list beside a `reg*` operand is left open: it holds names, which are
/// not resolved from a parameter.
pub(super) fn listed_oid(oid: i32) -> Option<i32> {
    let names =
        binder::parameter_data_type_for_oid(oid).is_some_and(|data_type| is_name_alias(&data_type));
    (!names).then_some(oid)
}

/// The array type `value op ANY($1)` gives its parameter, by the identity of `value`'s type.
pub(super) fn array_oid(element: i32) -> Option<i32> {
    array_of(&binder::parameter_data_type_for_oid(element)?).map(|array| type_oid(&array))
}

/// The type `$1 op ANY(array)` gives its parameter, by the identity of the array's type.
pub(super) fn element_oid(array: i32) -> Option<i32> {
    element_of(&binder::parameter_data_type_for_oid(array)?).map(|element| type_oid(&element))
}

pub(super) const fn is_comparison(op: &ast::BinaryOp) -> bool {
    matches!(
        op,
        ast::BinaryOp::Eq
            | ast::BinaryOp::NotEq
            | ast::BinaryOp::IsDistinctFrom
            | ast::BinaryOp::IsNotDistinctFrom
            | ast::BinaryOp::Lt
            | ast::BinaryOp::Lte
            | ast::BinaryOp::Gt
            | ast::BinaryOp::Gte
    )
}

/// Whether the type that is known here for `value` may differ from the one that
/// `PostgreSQL` gives it, as for arithmetic. A condition is a `boolean` in both.
pub(super) fn is_computed(value: &ast::Expr) -> bool {
    matches!(value, ast::Expr::Binary { op, .. } if !is_condition(op))
}

const fn is_condition(op: &ast::BinaryOp) -> bool {
    is_comparison(op)
        || matches!(
            op,
            ast::BinaryOp::And
                | ast::BinaryOp::Or
                | ast::BinaryOp::Quantified { .. }
                | ast::BinaryOp::JsonbCompare { .. }
                | ast::BinaryOp::JsonbKeyExists
                | ast::BinaryOp::JsonbKeyExistsAny
                | ast::BinaryOp::JsonbKeyExistsAll
                | ast::BinaryOp::JsonPathExists
                | ast::BinaryOp::JsonPathMatch
                | ast::BinaryOp::Typed {
                    operator: TypedOperator::ContainsOrEqual
                        | TypedOperator::ContainedOrEqual
                        | TypedOperator::Overlap,
                }
        )
}

/// The type one operand of `op` gives the other.
pub(super) fn operand_type(op: &ast::BinaryOp, data_type: &DataType) -> DataType {
    if matches!(op, ast::BinaryOp::Concat) && *data_type == DataType::Json {
        DataType::Text
    } else if is_comparison(op) {
        compared_type(data_type)
    } else {
        data_type.clone()
    }
}

fn type_oid(data_type: &DataType) -> i32 {
    i32::try_from(data_type.type_oid()).unwrap_or(i32::MAX)
}

fn is_name_alias(data_type: &DataType) -> bool {
    matches!(data_type.flattened(), DataType::ObjectId(kind) if kind.is_alias())
}

/// PostgreSQL has no `json` comparison and no array of arrays, and a vector or a composite
/// value has no array parameter.
fn takes_no_array(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::Array(_)
            | DataType::Vector(_)
            | DataType::Json
            | DataType::JsonPath
            | DataType::Composite(_)
            | DataType::Null
    )
}

fn array_of(element: &DataType) -> Option<DataType> {
    let element = element.flattened();
    (!takes_no_array(element)).then(|| DataType::Array(Box::new(compared_type(element))))
}

fn element_of(array: &DataType) -> Option<DataType> {
    let DataType::Array(element) = array.flattened() else {
        return None;
    };
    let element = element.flattened();
    (!takes_no_array(element)).then(|| compared_type(element))
}

/// `value op ANY($1)` and `$1 op ANY(array)`. Returns whether the other operand decided the
/// parameter, which then takes no demand from it.
pub(super) fn infer_quantified(
    left: &ast::Expr,
    op: &ast::BinaryOp,
    right: &ast::Expr,
    field_types: &FieldTypeMap,
    oids: &mut ParameterInference,
) -> bool {
    if !matches!(op, ast::BinaryOp::Quantified { .. }) {
        return false;
    }
    let known = |expr: &ast::Expr| match expr {
        ast::Expr::Binary { op, .. } => is_condition(op).then_some(DataType::Boolean),
        expr => binder::known_expr_type(expr, field_types),
    };
    let typed = match (left, right) {
        (ast::Expr::Param(_), array) => known(array)
            .and_then(|array| element_of(&array))
            .map(|data_type| (left, data_type)),
        (value, ast::Expr::Param(_)) => known(value)
            .and_then(|value| array_of(&value))
            .map(|data_type| (right, data_type)),
        (value, ast::Expr::Function(function))
            if function.name == ast::ARRAY_CONSTRUCTOR_FUNCTION =>
        {
            // The elements are compared with `value`. The array stays undecided.
            if let Some(data_type) = known(value).and_then(|value| array_of(&value)) {
                infer_parameter_type_from_expected_expr(right, &data_type, oids);
            }
            None
        }
        _ => None,
    };
    let Some((parameter, data_type)) = typed else {
        return false;
    };
    infer_parameter_type_from_expected_expr(parameter, &data_type, oids);
    true
}

/// For a comparison or a single-element array operation, either operand
/// can determine the type of an undeclared parameter on the other side.
pub(super) fn infer_compared_arguments(
    function: &ast::FunctionCall,
    function_id: FunctionId,
    field_types: &FieldTypeMap,
    oids: &mut ParameterInference,
) {
    match (function_id, function.args.as_slice()) {
        (FunctionId::NullIf, [left, right]) => {
            let data_type = column_expr_type(left, field_types)
                .or_else(|| column_expr_type(right, field_types))
                .map(compared_type);
            if let Some(data_type) = data_type {
                for operand in [left, right] {
                    infer_parameter_type_from_expected_expr(operand, &data_type, oids);
                }
            }
        }
        (
            FunctionId::ArrayPosition
            | FunctionId::ArrayPositions
            | FunctionId::ArrayAppend
            | FunctionId::ArrayRemove,
            [array, value, ..],
        )
        | (FunctionId::ArrayPrepend, [value, array]) => {
            if let Some(element) = column_expr_type(array, field_types).and_then(element_of) {
                infer_parameter_type_from_expected_expr(value, &element, oids);
            } else if let Some(data_type) = column_expr_type(value, field_types).and_then(array_of)
            {
                infer_parameter_type_from_expected_expr(array, &data_type, oids);
            }
        }
        (FunctionId::ArrayReplace, [array, values @ ..]) => {
            if let Some(element) = column_expr_type(array, field_types).and_then(element_of) {
                for value in values {
                    infer_parameter_type_from_expected_expr(value, &element, oids);
                }
            }
        }
        _ => {}
    }
}

pub(super) fn infer_between(
    [expr, low, high]: [&ast::Expr; 3],
    field_types: &FieldTypeMap,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    let data_type = column_expr_type(expr, field_types)
        .or_else(|| bare_column_type([low, high], field_types))
        .cloned()
        .or_else(|| calculated_type([expr, low, high], field_types, catalog, oids))
        .map(|data_type| compared_type(&data_type));
    if let Some(data_type) = data_type {
        oids.without_context_demands(|oids| {
            for operand in [expr, low, high] {
                infer_parameter_type_from_expected_expr(operand, &data_type, oids);
            }
        });
    }
    record_operand_parameter_demand(low, expr, field_types, oids);
    record_operand_parameter_demand(high, expr, field_types, oids);
    record_operand_parameter_demand(expr, low, field_types, oids);
    record_operand_parameter_demand(expr, high, field_types, oids);
    infer_parameter_type_oids_expr(expr, field_types, catalog, oids);
    infer_parameter_type_oids_expr(low, field_types, catalog, oids);
    infer_parameter_type_oids_expr(high, field_types, catalog, oids);
}

pub(super) fn infer_in_list(
    expr: &ast::Expr,
    values: &[ast::Expr],
    field_types: &FieldTypeMap,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    if !oids.check() {
        return;
    }
    // PostgreSQL compares a single value as `=` does, and keeps the operand's type for more.
    let list = values
        .iter()
        .filter(|value| !matches!(value, ast::Expr::Column(_)))
        .count()
        > 1;
    let data_type = column_expr_type(expr, field_types)
        .or_else(|| bare_column_type(values, field_types))
        .cloned()
        .or_else(|| {
            let operands = std::iter::once(expr).chain(values);
            calculated_type(operands, field_types, catalog, oids)
        });
    if let Some(data_type) = data_type {
        let data_type = if list {
            data_type.flattened().clone()
        } else {
            compared_type(&data_type)
        };
        for operand in std::iter::once(expr).chain(values) {
            oids.without_context_demands(|oids| {
                infer_parameter_type_from_expected_expr(operand, &data_type, oids);
            });
        }
    }
    infer_parameter_type_oids_expr(expr, field_types, catalog, oids);
    for value in values {
        record_operand_parameter_demand(value, expr, field_types, oids);
        record_operand_parameter_demand(expr, value, field_types, oids);
        infer_parameter_type_oids_expr(value, field_types, catalog, oids);
    }
}

/// The type of the first operand that is a column itself.
fn bare_column_type<'a, 'e>(
    operands: impl IntoIterator<Item = &'e ast::Expr>,
    field_types: &'a FieldTypeMap,
) -> Option<&'a DataType> {
    operands
        .into_iter()
        .filter(|operand| matches!(operand, ast::Expr::Column(_)))
        .find_map(|operand| column_expr_type(operand, field_types))
}
