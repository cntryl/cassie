//! The type of an undeclared parameter inside `ARRAY[...]` of a write (#2346).
//! A query types it in the occurrence fold.
//!
//! A type that the elements give is recorded and applied once every other
//! context of the parameter has been read.

use super::calculation_types::Calculation;
use super::inference::infer_parameter_type_from_expected_expr;
use super::{ParameterInference, UNKNOWN_PARAMETER_TYPE_OID};
use crate::catalog::Catalog;
use crate::sql::ast::{
    Expr, FunctionCall, QueryStatement, SelectItem, SubqueryExpr, SubqueryKind,
    ARRAY_CONSTRUCTOR_FUNCTION,
};
use crate::sql::{binder, FieldTypeMap};
use crate::types::{extended::ExtendedType, DataType};
use cassie_binder::conditional::common_case_type;

/// Gives each open parameter the common type of the other elements, as
/// `PostgreSQL` does. Nothing is told where no element has a known type, or
/// where two have no common one.
pub(super) fn infer(
    function: &FunctionCall,
    field_types: &FieldTypeMap,
    catalog: &Catalog,
    inference: &mut ParameterInference,
) {
    let mut common = DataType::Null;
    let mut open = Vec::new();
    for element in &function.args {
        if !inference.check() {
            return;
        }
        if let Expr::Param(index) = element {
            if inference
                .oids
                .get(*index)
                .is_some_and(|oid| matches!(*oid, 0 | UNKNOWN_PARAMETER_TYPE_OID))
            {
                open.push(*index);
                continue;
            }
        }
        // A quoted literal takes the type of the others.
        if matches!(element, Expr::StringLiteral(_) | Expr::Null) {
            continue;
        }
        let Some(next) = element_type(element, field_types, catalog, inference)
            .and_then(|data_type| common_case_type(common, data_type))
        else {
            return;
        };
        common = next;
    }
    if common != DataType::Null {
        inference
            .array_elements
            .extend(open.into_iter().map(|index| (index, common.clone())));
    }
}

/// Gives the parameters of `ARRAY[...]::T[]` the type `T`.
pub(super) fn infer_cast(expr: &Expr, data_type: &DataType, inference: &mut ParameterInference) {
    let (Expr::Function(function), DataType::Array(element)) = (expr, data_type.flattened()) else {
        return;
    };
    if function.name != ARRAY_CONSTRUCTOR_FUNCTION {
        return;
    }
    for argument in &function.args {
        if matches!(argument, Expr::Function(inner) if inner.name == ARRAY_CONSTRUCTOR_FUNCTION) {
            infer_cast(argument, data_type, inference);
        } else {
            infer_parameter_type_from_expected_expr(argument, element, inference);
        }
    }
}

/// An array of unknown elements that is written to or compared with a character
/// array is a text array, as `PostgreSQL` makes it. Anywhere else its
/// parameters stay open: `PostgreSQL` refuses a text array beside numbers,
/// which Cassie would compare.
pub(super) fn infer_expected(
    function: &FunctionCall,
    data_type: &DataType,
    inference: &mut ParameterInference,
) {
    let DataType::Array(element) = data_type.flattened() else {
        return;
    };
    if !matches!(
        element.flattened(),
        DataType::Name | DataType::Text | DataType::Char { .. } | DataType::Varchar { .. }
    ) {
        return;
    }
    for argument in &function.args {
        match argument {
            Expr::Param(index) => inference.text_array_elements.push(*index),
            Expr::Function(inner) if inner.name == ARRAY_CONSTRUCTOR_FUNCTION => {
                infer_expected(inner, data_type, inference);
            }
            _ => {}
        }
    }
}

fn element_type(
    element: &Expr,
    field_types: &FieldTypeMap,
    catalog: &Catalog,
    inference: &ParameterInference,
) -> Option<DataType> {
    match element {
        Expr::NumericLiteral(_) => Some(DataType::Extended(ExtendedType::Numeric(None))),
        Expr::Param(index) => inference.data_type_for_oid(*inference.oids.get(*index)?),
        Expr::Collate { expr, .. } => element_type(expr, field_types, catalog, inference),
        Expr::Subquery(subquery) => subquery_type(subquery, field_types, catalog, inference)
            .or_else(|| calculated_type(element, field_types, catalog, inference)),
        _ => calculated_type(element, field_types, catalog, inference),
    }
}

/// The type of a scalar subquery that gives a literal or a column.
fn subquery_type(
    subquery: &SubqueryExpr,
    outer: &FieldTypeMap,
    catalog: &Catalog,
    inference: &ParameterInference,
) -> Option<DataType> {
    let QueryStatement::Select(select) = &subquery.query.statement else {
        return None;
    };
    if !matches!(subquery.kind, SubqueryKind::Scalar) {
        return None;
    }
    let column;
    let output = match select.projection.as_slice() {
        [SelectItem::Expr { expr, .. }] => expr,
        [SelectItem::Column { name, .. }] => {
            column = Expr::Column(name.clone());
            &column
        }
        _ => return None,
    };
    let fields = crate::sql::source_field_type_map_with_parameters(
        &select.source,
        &select.ctes,
        catalog,
        &inference.oids,
    );
    // A name that the subquery's own source does not have is an outer column.
    let is_outer = matches!(output, Expr::Column(name)
        if crate::sql::field_type_for_column(&fields, name).is_none());
    let fields = if is_outer { outer } else { &fields };
    element_type(output, fields, catalog, inference)
}

fn calculated_type(
    element: &Expr,
    field_types: &FieldTypeMap,
    catalog: &Catalog,
    inference: &ParameterInference,
) -> Option<DataType> {
    let column = |name: &str| crate::sql::field_type_for_column(field_types, name).cloned();
    Calculation {
        catalog,
        scope: inference.scope,
        parameter_types: &inference.oids,
        column: &column,
    }
    .oid(element)
    .and_then(|oid| inference.data_type_for_oid(oid))
    .or_else(|| binder::known_expr_type(element, field_types))
    .map(|data_type| data_type.flattened().clone())
}
