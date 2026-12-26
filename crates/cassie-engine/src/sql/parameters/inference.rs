//! Statement and operand traversal with shared scalar function input inference.

use super::array_elements;
use super::calculation_types;
use super::compared_types;
use super::function_inputs::{
    infer_function_parameter_type_oids, infer_procedure_parameter_type_oids,
};
use super::{ParameterInference, UNKNOWN_PARAMETER_TYPE_OID};
use crate::sql::ast::Expr;
use crate::sql::{
    ast, binder, column_expr_type, field_type_for_column, FieldTypeMap, QueryStatement,
};
use crate::types::DataType;
use std::collections::HashMap;

#[path = "subquery_parameters.rs"]
mod subquery_parameters;

pub(super) fn infer_parameter_type_oids_query(
    statement: &QueryStatement,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    if !oids.check() {
        return;
    }
    let outer_with_queries = oids.with_queries.len();
    match statement {
        QueryStatement::Select(statement) => {
            infer_select_parameter_type_oids(statement, catalog, oids);
        }
        QueryStatement::Insert(statement) => {
            super::with_queries::enter_write(&statement.ctes, catalog, oids);
            super::writes::infer_insert_parameter_type_oids(statement, catalog, oids);
        }
        QueryStatement::Update(statement) => {
            super::with_queries::enter_write(&statement.ctes, catalog, oids);
            super::writes::infer_update_parameter_type_oids(statement, catalog, oids);
        }
        QueryStatement::Delete(statement) => {
            super::with_queries::enter_write(&statement.ctes, catalog, oids);
            super::writes::infer_delete_parameter_type_oids(statement, catalog, oids);
        }
        QueryStatement::Merge(statement) => super::merge::infer(statement, catalog, oids),
        QueryStatement::CallProcedure(statement) => {
            infer_procedure_parameter_type_oids(statement, catalog, oids);
        }
        QueryStatement::Explain(statement) => {
            infer_parameter_type_oids_query(&statement.statement.statement, catalog, oids);
        }
        _ => {}
    }
    oids.with_queries.truncate(outer_with_queries);
}

pub(super) fn infer_select_parameter_type_oids(
    statement: &ast::SelectStatement,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    if !oids.check() {
        return;
    }
    let outer_with_queries = oids.with_queries.len();
    let field_types = super::with_queries::enter(statement, catalog, oids);
    infer_source_parameter_type_oids(&statement.source, &field_types, catalog, oids);
    for item in &statement.projection {
        infer_select_item_parameter_type_oids(item, &field_types, catalog, oids);
    }
    if let Some(filter) = &statement.filter {
        infer_parameter_type_from_expected_expr(filter, &DataType::Boolean, oids);
        infer_parameter_type_oids_expr(filter, &field_types, catalog, oids);
    }
    for expr in &statement.distinct_on {
        infer_parameter_type_oids_expr(expr, &field_types, catalog, oids);
    }
    for expr in &statement.group_by {
        infer_parameter_type_oids_expr(expr, &field_types, catalog, oids);
    }
    if let Some(having) = &statement.having {
        infer_parameter_type_from_expected_expr(having, &DataType::Boolean, oids);
        infer_parameter_type_oids_expr(having, &field_types, catalog, oids);
    }
    for order in &statement.order {
        infer_parameter_type_oids_expr(&order.expr, &field_types, catalog, oids);
    }
    for bound in statement.limit.iter().chain(&statement.offset) {
        infer_bound_parameter_types(bound, oids);
    }
    if let Some(set) = &statement.set {
        infer_select_parameter_type_oids(&set.right, catalog, oids);
    }
    oids.with_queries.truncate(outer_with_queries);
}

/// A bare output of a derived table or a WITH query defaults to text after
/// the rest of that query has had a chance to constrain the same parameter.
pub(super) fn infer_source_select(
    select: &ast::SelectStatement,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    infer_select_parameter_type_oids(select, catalog, oids);
    if !oids.default_source_parameters {
        return;
    }
    for item in &select.projection {
        if let ast::SelectItem::Expr {
            expr: ast::Expr::Param(index),
            ..
        } = item
        {
            set_parameter_type_oid(oids, *index, &DataType::Text);
        }
    }
}

pub(super) fn infer_source_parameter_type_oids(
    source: &ast::QuerySource,
    field_types: &FieldTypeMap,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    if !oids.check() {
        return;
    }
    match source {
        ast::QuerySource::Values { rows } => {
            for expr in rows.iter().flatten() {
                infer_parameter_type_oids_expr(expr, field_types, catalog, oids);
            }
            if let Ok(schema) = binder::values::schema(rows, &HashMap::new(), &oids.oids) {
                for row in rows {
                    for (expr, field) in row.iter().zip(&schema.fields) {
                        if let ast::Expr::Param(index) = expr {
                            set_parameter_type_oid(oids, *index, &field.data_type);
                        }
                    }
                }
            }
        }
        ast::QuerySource::TableFunction { function, .. } => {
            infer_function_parameter_type_oids(function, field_types, catalog, oids);
        }
        ast::QuerySource::Aliased { source, .. } => {
            infer_source_parameter_type_oids(source, field_types, catalog, oids);
        }
        ast::QuerySource::TableSample {
            source,
            rate,
            repeatable,
            ..
        } => {
            infer_source_parameter_type_oids(source, field_types, catalog, oids);
            infer_parameter_type_from_expected_expr(
                rate,
                &DataType::Extended(crate::types::extended::ExtendedType::Real),
                oids,
            );
            infer_parameter_type_oids_expr(rate, field_types, catalog, oids);
            if let Some(seed) = repeatable {
                infer_parameter_type_from_expected_expr(seed, &DataType::Float, oids);
                infer_parameter_type_oids_expr(seed, field_types, catalog, oids);
            }
        }
        ast::QuerySource::Join {
            left, right, on, ..
        } => {
            infer_source_parameter_type_oids(left, field_types, catalog, oids);
            infer_source_parameter_type_oids(right, field_types, catalog, oids);
            infer_parameter_type_from_expected_expr(on, &DataType::Boolean, oids);
            infer_parameter_type_oids_expr(on, field_types, catalog, oids);
        }
        ast::QuerySource::Subquery { select, .. } => {
            infer_source_select(select, catalog, oids);
        }
        ast::QuerySource::Collection(_)
        | ast::QuerySource::Cte(_)
        | ast::QuerySource::SingleRow => {}
    }
}

pub(super) fn infer_assignment_parameter_type_oids(
    assignments: &[(String, ast::Expr)],
    field_types: &FieldTypeMap,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    if !oids.check() {
        return;
    }
    for (field, expr) in assignments {
        if let Some(data_type) = field_type_for_column(field_types, field) {
            infer_parameter_type_from_write_target_expr(
                expr,
                data_type,
                field_types,
                catalog,
                oids,
            );
        } else {
            infer_parameter_type_oids_expr(expr, field_types, catalog, oids);
        }
    }
}

pub(super) fn infer_select_item_parameter_type_oids(
    item: &ast::SelectItem,
    field_types: &FieldTypeMap,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    if !oids.check() {
        return;
    }
    match item {
        ast::SelectItem::Wildcard | ast::SelectItem::Column { .. } => {}
        ast::SelectItem::Function { function, .. } => {
            infer_function_parameter_type_oids(function, field_types, catalog, oids);
        }
        ast::SelectItem::Expr { expr, .. } => {
            infer_parameter_type_oids_expr(expr, field_types, catalog, oids);
        }
        ast::SelectItem::WindowFunction { function, .. } => {
            let metadata = crate::sql::functions::window_function(&function.name);
            let integer_argument = if function.name.eq_ignore_ascii_case("ntile") {
                function.args.first()
            } else {
                metadata.and_then(|metadata| {
                    let argument_index =
                        metadata
                            .signature(function.args.len())?
                            .iter()
                            .position(|argument| {
                                *argument == crate::sql::functions::WindowArgumentType::Int4
                            })?;
                    function.args.get(argument_index)
                })
            };
            if let Some(argument) = integer_argument {
                infer_parameter_type_from_expected_expr(argument, &DataType::Int, oids);
            }
            let default_input = if matches!(
                metadata.map(|metadata| metadata.id),
                Some(
                    crate::sql::functions::FunctionId::Lag
                        | crate::sql::functions::FunctionId::Lead
                )
            ) {
                function
                    .args
                    .get(2)
                    .zip(function.args.first())
                    .and_then(|(default, value)| {
                        let value_type = known_expr_type_with_parameters(value, field_types, oids);
                        let default_type =
                            known_expr_type_with_parameters(default, field_types, oids);
                        let (input, resolve_unknown) = match (value_type, default_type) {
                            (Some(data_type), _) if data_type != DataType::Null => {
                                (Some((default, data_type)), false)
                            }
                            (_, Some(data_type)) if data_type != DataType::Null => {
                                (Some((value, data_type)), false)
                            }
                            _ => (None, true),
                        };
                        if resolve_unknown {
                            infer_parameter_type_from_expected_expr(value, &DataType::Text, oids);
                            infer_parameter_type_from_expected_expr(default, &DataType::Text, oids);
                        }
                        input
                    })
            } else {
                None
            };
            if let Some((default, data_type)) = default_input {
                infer_parameter_type_from_expected_expr(default, &data_type, oids);
            }
            for arg in &function.args {
                infer_parameter_type_oids_expr(arg, field_types, catalog, oids);
            }
            if let Some(filter) = &function.filter {
                infer_parameter_type_from_expected_expr(filter, &DataType::Boolean, oids);
                infer_parameter_type_oids_expr(filter, field_types, catalog, oids);
            }
            if crate::sql::functions::aggregate_window_function(&function.name).is_some_and(
                |metadata| crate::sql::functions::regression::is_regression_function(metadata.id),
            ) {
                for argument in &function.args {
                    infer_parameter_type_from_expected_expr(argument, &DataType::Float, oids);
                }
            }
            for expr in &function.partition_by {
                infer_parameter_type_oids_expr(expr, field_types, catalog, oids);
            }
            for order in &function.order_by {
                infer_parameter_type_oids_expr(&order.expr, field_types, catalog, oids);
            }
        }
    }
}

fn known_expr_type_with_parameters(
    expr: &ast::Expr,
    field_types: &FieldTypeMap,
    oids: &ParameterInference,
) -> Option<DataType> {
    binder::known_expr_type(expr, field_types).or_else(|| {
        let ast::Expr::Param(index) = expr else {
            return None;
        };
        let oid = *oids.oids.get(*index)?;
        if matches!(oid, 0 | UNKNOWN_PARAMETER_TYPE_OID) {
            return None;
        }
        oids.data_type_for_oid(oid)
    })
}

pub(super) fn infer_parameter_type_oids_expr(
    expr: &ast::Expr,
    field_types: &FieldTypeMap,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    if !oids.check() {
        return;
    }
    match expr {
        ast::Expr::Case {
            operand,
            branches,
            else_expr,
        } => infer_case_expression_parameter_types(
            operand.as_deref(),
            branches,
            else_expr.as_deref(),
            field_types,
            catalog,
            oids,
        ),
        ast::Expr::RowCompare(comparison) => {
            for (left, right) in comparison.left.iter().zip(&comparison.right) {
                infer_binary_parameter_type_oids(
                    left,
                    &comparison.op.binary(),
                    right,
                    field_types,
                    catalog,
                    oids,
                );
            }
        }
        ast::Expr::ArraySubscript { array, subscripts } => {
            for subscript in subscripts {
                match subscript {
                    ast::ArraySubscript::Index(index) => {
                        infer_parameter_type_from_expected_expr(index, &DataType::Int, oids);
                        infer_parameter_type_oids_expr(index, field_types, catalog, oids);
                    }
                    ast::ArraySubscript::Slice { lower, upper } => {
                        for bound in lower.iter().chain(upper) {
                            infer_parameter_type_from_expected_expr(bound, &DataType::Int, oids);
                            infer_parameter_type_oids_expr(bound, field_types, catalog, oids);
                        }
                    }
                }
            }
            infer_parameter_type_oids_expr(array, field_types, catalog, oids);
        }
        ast::Expr::Binary { left, op, right } => {
            infer_binary_parameter_type_oids(left, op, right, field_types, catalog, oids);
        }
        ast::Expr::InList { expr, values, .. } => {
            compared_types::infer_in_list(expr, values, field_types, catalog, oids);
        }
        expression @ ast::Expr::Like { .. } => {
            infer_like_parameter_type_oids(expression, field_types, catalog, oids);
        }
        ast::Expr::Between {
            expr, low, high, ..
        } => {
            compared_types::infer_between([expr, low, high], field_types, catalog, oids);
        }
        ast::Expr::TruthTest { expr, .. } | ast::Expr::Not { expr } => {
            infer_parameter_type_from_expected_expr(expr, &DataType::Boolean, oids);
            infer_parameter_type_oids_expr(expr, field_types, catalog, oids);
        }
        ast::Expr::UnaryNumeric {
            op: ast::UnaryNumericOp::SquareRoot | ast::UnaryNumericOp::CubeRoot,
            expr,
        } => {
            infer_parameter_type_from_expected_expr(expr, &DataType::Float, oids);
            infer_parameter_type_oids_expr(expr, field_types, catalog, oids);
        }
        ast::Expr::IsNull { expr, .. }
        | ast::Expr::UnaryNumeric { expr, .. }
        | ast::Expr::IntegerNegate { expr, .. }
        | ast::Expr::Collate { expr, .. } => {
            infer_parameter_type_oids_expr(expr, field_types, catalog, oids);
        }
        ast::Expr::Cast {
            expr, data_type, ..
        } => {
            oids.without_context_demands(|oids| {
                array_elements::infer_cast(expr, data_type, oids);
                infer_parameter_type_from_expected_expr(expr, data_type, oids);
            });
            infer_parameter_type_oids_expr(expr, field_types, catalog, oids);
        }
        ast::Expr::Exists(_) | ast::Expr::Subquery(_) => {
            subquery_parameters::infer(expr, field_types, catalog, oids);
        }
        ast::Expr::Function(function) => {
            infer_function_parameter_type_oids(function, field_types, catalog, oids);
        }
        ast::Expr::Column(_)
        | ast::Expr::Param(_)
        | ast::Expr::StringLiteral(_)
        | ast::Expr::NumberLiteral(_)
        | ast::Expr::IntegerLiteral(_)
        | ast::Expr::NumericLiteral(_)
        | ast::Expr::BoolLiteral(_)
        | ast::Expr::Null => {}
    }
}

fn infer_case_expression_parameter_types(
    operand: Option<&ast::Expr>,
    branches: &[(ast::Expr, ast::Expr)],
    else_expr: Option<&ast::Expr>,
    field_types: &FieldTypeMap,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    if let Some(operand) = operand {
        infer_parameter_type_oids_expr(operand, field_types, catalog, oids);
    }
    let operand_type = operand.and_then(|operand| {
        column_expr_type(operand, field_types)
            .cloned()
            .or_else(|| calculation_types::calculated_type([operand], field_types, catalog, oids))
    });
    for (when, then) in branches {
        if operand.is_none() {
            infer_parameter_type_from_expected_expr(when, &DataType::Boolean, oids);
        }
        if let Some(data_type) = operand_type.as_ref() {
            let data_type = compared_types::compared_type(data_type);
            oids.without_context_demands(|oids| {
                infer_parameter_type_from_expected_expr(when, &data_type, oids);
            });
        }
        if let Some(operand) = operand {
            record_operand_parameter_demand(when, operand, field_types, oids);
        }
        infer_parameter_type_oids_expr(when, field_types, catalog, oids);
        infer_parameter_type_oids_expr(then, field_types, catalog, oids);
    }
    if let Some(else_expr) = else_expr {
        infer_parameter_type_oids_expr(else_expr, field_types, catalog, oids);
    }
    infer_case_result_parameter_types(branches, else_expr, field_types, oids);
}

fn infer_json_extraction(
    left: &ast::Expr,
    right: &ast::Expr,
    path: bool,
    field_types: &FieldTypeMap,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    let selector_type = if path {
        DataType::Array(Box::new(DataType::Text))
    } else if matches!(
        binder::known_expr_type(right, field_types),
        Some(DataType::Int | DataType::SmallInt | DataType::BigInt)
    ) {
        DataType::Int
    } else {
        DataType::Text
    };
    infer_parameter_type_from_expected_expr(
        left,
        &binder::known_expr_type(left, field_types)
            .filter(DataType::is_json)
            .unwrap_or(DataType::Jsonb),
        oids,
    );
    infer_parameter_type_from_expected_expr(right, &selector_type, oids);
    infer_parameter_type_oids_expr(left, field_types, catalog, oids);
    infer_parameter_type_oids_expr(right, field_types, catalog, oids);
}

fn infer_binary_parameter_type_oids(
    left: &ast::Expr,
    op: &ast::BinaryOp,
    right: &ast::Expr,
    field_types: &FieldTypeMap,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    if !oids.check() {
        return;
    }
    if compared_types::infer_quantified(left, op, right, field_types, oids) {
        infer_parameter_type_oids_expr(left, field_types, catalog, oids);
        infer_parameter_type_oids_expr(right, field_types, catalog, oids);
        return;
    }
    if matches!(op, ast::BinaryOp::Sub)
        && binder::known_expr_type(left, field_types).is_some_and(|kind| kind.is_json())
    {
        infer_parameter_type_from_expected_expr(right, &DataType::Text, oids);
        infer_parameter_type_oids_expr(left, field_types, catalog, oids);
        infer_parameter_type_oids_expr(right, field_types, catalog, oids);
        return;
    }
    if let ast::BinaryOp::JsonExtract { path, .. } = op {
        infer_json_extraction(left, right, *path, field_types, catalog, oids);
        return;
    }
    if matches!(
        op,
        ast::BinaryOp::JsonPathExists | ast::BinaryOp::JsonPathMatch
    ) {
        infer_jsonpath_operator(left, right, field_types, catalog, oids);
        return;
    }
    if matches!(op, ast::BinaryOp::JsonbDeletePath) {
        infer_json_delete_path(left, right, field_types, catalog, oids);
        return;
    }
    match op {
        ast::BinaryOp::JsonbKeyExists
        | ast::BinaryOp::JsonbKeyExistsAny
        | ast::BinaryOp::JsonbKeyExistsAll => {
            infer_json_key_operator(left, op, right, field_types, catalog, oids);
            return;
        }
        _ => {}
    }
    if matches!(op, ast::BinaryOp::Bitwise { operation } | ast::BinaryOp::Integer { operation, .. } if operation.is_shift())
    {
        if let ast::Expr::Param(slot) = left {
            if oids
                .oids
                .get(*slot)
                .is_some_and(|oid| matches!(*oid, 0 | 705))
            {
                infer_parameter_type_from_expected_expr(left, &DataType::Int, oids);
            }
        }
        infer_parameter_type_from_expected_expr(right, &DataType::Int, oids);
        infer_parameter_type_oids_expr(left, field_types, catalog, oids);
        infer_parameter_type_oids_expr(right, field_types, catalog, oids);
        return;
    }
    if matches!(op, ast::BinaryOp::And | ast::BinaryOp::Or) {
        infer_parameter_type_from_expected_expr(left, &DataType::Boolean, oids);
        infer_parameter_type_from_expected_expr(right, &DataType::Boolean, oids);
    } else {
        record_operand_parameter_demand(left, right, field_types, oids);
        record_operand_parameter_demand(right, left, field_types, oids);
    }
    // Preserve existing OID inference while recording the actual operand result type above.
    oids.without_context_demands(|oids| {
        calculation_types::infer_operator_operands(left, op, right, field_types, catalog, oids);
        if let Some(data_type) = binder::known_expr_type(left, field_types) {
            infer_parameter_type_from_expected_expr(left, &data_type, oids);
            let other = compared_types::operand_type(op, &data_type);
            infer_parameter_type_from_expected_expr(right, &other, oids);
        }
        if let Some(data_type) = binder::known_expr_type(right, field_types) {
            let other = compared_types::operand_type(op, &data_type);
            infer_parameter_type_from_expected_expr(left, &other, oids);
            infer_parameter_type_from_expected_expr(right, &data_type, oids);
        }
    });
    infer_parameter_type_oids_expr(left, field_types, catalog, oids);
    infer_parameter_type_oids_expr(right, field_types, catalog, oids);
    oids.without_context_demands(|oids| {
        calculation_types::infer_beside_calculation(left, op, right, field_types, catalog, oids);
    });
}

fn infer_jsonpath_operator(
    left: &ast::Expr,
    right: &ast::Expr,
    field_types: &FieldTypeMap,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    let document_type = binder::known_expr_type(left, field_types)
        .filter(DataType::is_json)
        .unwrap_or(DataType::Jsonb);
    infer_parameter_type_from_expected_expr(left, &document_type, oids);
    infer_parameter_type_from_expected_expr(right, &DataType::JsonPath, oids);
    infer_parameter_type_oids_expr(left, field_types, catalog, oids);
    infer_parameter_type_oids_expr(right, field_types, catalog, oids);
}

fn infer_json_delete_path(
    left: &ast::Expr,
    right: &ast::Expr,
    field_types: &FieldTypeMap,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    let document_type = binder::known_expr_type(left, field_types)
        .filter(DataType::is_json)
        .unwrap_or(DataType::Jsonb);
    let path_type = DataType::Array(Box::new(DataType::Text));
    infer_parameter_type_from_expected_expr(left, &document_type, oids);
    infer_parameter_type_from_expected_expr(right, &path_type, oids);
    infer_parameter_type_oids_expr(left, field_types, catalog, oids);
    infer_parameter_type_oids_expr(right, field_types, catalog, oids);
}

fn infer_json_key_operator(
    left: &ast::Expr,
    op: &ast::BinaryOp,
    right: &ast::Expr,
    field_types: &FieldTypeMap,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    let document_type = binder::known_expr_type(left, field_types)
        .filter(DataType::is_json)
        .unwrap_or(DataType::Jsonb);
    let key_type = if matches!(op, ast::BinaryOp::JsonbKeyExists) {
        DataType::Text
    } else {
        DataType::Array(Box::new(DataType::Text))
    };
    infer_parameter_type_from_expected_expr(left, &document_type, oids);
    infer_parameter_type_from_expected_expr(right, &key_type, oids);
    infer_parameter_type_oids_expr(left, field_types, catalog, oids);
    infer_parameter_type_oids_expr(right, field_types, catalog, oids);
}

pub(super) fn record_operand_parameter_demand(
    parameter: &ast::Expr,
    operand: &ast::Expr,
    field_types: &FieldTypeMap,
    oids: &mut ParameterInference,
) {
    if !oids.check() {
        return;
    }
    if let Some(data_type) = binder::known_expr_type(operand, field_types) {
        oids.record_expression_demand(parameter, &data_type);
    }
}

/// Types bare `$n` CASE results from the first sibling result whose type is
/// known, mirroring PostgreSQL's CASE result unification.
fn infer_case_result_parameter_types(
    branches: &[(ast::Expr, ast::Expr)],
    else_expr: Option<&ast::Expr>,
    field_types: &FieldTypeMap,
    oids: &mut ParameterInference,
) {
    if !oids.check() {
        return;
    }
    let results = || branches.iter().map(|(_, then)| then).chain(else_expr);
    let Some(data_type) = results()
        .filter_map(|result| binder::known_expr_type(result, field_types))
        .find(|data_type| *data_type != DataType::Null)
    else {
        return;
    };
    for result in results() {
        infer_parameter_type_from_expected_expr(result, &data_type, oids);
    }
}

pub(super) fn infer_parameter_type_from_expected_expr(
    expr: &ast::Expr,
    data_type: &DataType,
    oids: &mut ParameterInference,
) {
    if !oids.check() {
        return;
    }
    match expr {
        ast::Expr::Param(index) => set_parameter_type_oid(oids, *index, data_type),
        ast::Expr::ArraySubscript { array, subscripts } => {
            let array_type = match data_type {
                DataType::Array(_) => data_type.clone(),
                data_type => DataType::Array(Box::new(data_type.clone())),
            };
            infer_parameter_type_from_expected_expr(array, &array_type, oids);
            for subscript in subscripts {
                match subscript {
                    ast::ArraySubscript::Index(index) => {
                        infer_parameter_type_from_expected_expr(index, &DataType::Int, oids);
                    }
                    ast::ArraySubscript::Slice { lower, upper } => {
                        for bound in lower.iter().chain(upper) {
                            infer_parameter_type_from_expected_expr(bound, &DataType::Int, oids);
                        }
                    }
                }
            }
        }
        ast::Expr::Cast {
            expr, data_type, ..
        } => {
            oids.without_context_demands(|oids| {
                infer_parameter_type_from_expected_expr(expr, data_type, oids);
            });
        }
        ast::Expr::Collate { expr, .. } => {
            infer_parameter_type_from_expected_expr(expr, data_type, oids);
        }
        ast::Expr::Function(function) if function.name == ast::ARRAY_CONSTRUCTOR_FUNCTION => {
            array_elements::infer_expected(function, data_type, oids);
        }
        ast::Expr::Function(function)
            if function.name.eq_ignore_ascii_case("coalesce")
                || function.name.eq_ignore_ascii_case("greatest")
                || function.name.eq_ignore_ascii_case("least") =>
        {
            for argument in &function.args {
                infer_parameter_type_from_expected_expr(argument, data_type, oids);
            }
        }
        _ => {}
    }
}

pub(super) fn infer_parameter_type_from_write_target_expr(
    expr: &ast::Expr,
    data_type: &DataType,
    field_types: &FieldTypeMap,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    match expr {
        ast::Expr::Function(function) if function.name == ast::ARRAY_CONSTRUCTOR_FUNCTION => {
            infer_parameter_type_oids_expr(expr, field_types, catalog, oids);
            array_elements::infer_expected(function, data_type, oids);
        }
        _ => {
            infer_parameter_type_from_expected_expr(expr, data_type, oids);
            infer_parameter_type_oids_expr(expr, field_types, catalog, oids);
        }
    }
}

fn set_parameter_type_oid(oids: &mut ParameterInference, index: usize, data_type: &DataType) {
    oids.record_type_demand(index, data_type);
    let resolved = oids.oid_for_data_type(data_type);
    if let Some(oid) = oids.oids.get_mut(index) {
        if *oid == UNKNOWN_PARAMETER_TYPE_OID {
            *oid = resolved;
        }
    }
}

fn infer_bound_parameter_types(expr: &Expr, oids: &mut ParameterInference) {
    match expr {
        Expr::Param(index) => set_parameter_type_oid(oids, *index, &DataType::BigInt),
        Expr::Cast {
            expr, data_type, ..
        } => {
            infer_parameter_type_from_expected_expr(expr, data_type, oids);
            infer_cast_parameters(expr, oids);
        }
        Expr::Collate { expr, .. } => infer_bound_parameter_types(expr, oids),
        _ => infer_cast_parameters(expr, oids),
    }
}

fn infer_cast_parameters(expr: &Expr, oids: &mut ParameterInference) {
    match expr {
        Expr::Cast {
            expr, data_type, ..
        } => {
            infer_parameter_type_from_expected_expr(expr, data_type, oids);
            infer_cast_parameters(expr, oids);
        }
        Expr::UnaryNumeric { expr, .. } | Expr::IntegerNegate { expr, .. } => {
            infer_cast_parameters(expr, oids);
        }
        Expr::Collate { expr, .. } => infer_cast_parameters(expr, oids),
        Expr::Binary { left, right, .. } => {
            infer_cast_parameters(left, oids);
            infer_cast_parameters(right, oids);
        }
        _ => {}
    }
}

fn infer_like_parameter_type_oids(
    expression: &ast::Expr,
    field_types: &FieldTypeMap,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    let ast::Expr::Like {
        expr,
        pattern,
        escape,
        ..
    } = expression
    else {
        unreachable!("LIKE inference dispatch")
    };
    for operand in [expr, pattern, escape] {
        infer_parameter_type_from_expected_expr(operand, &DataType::Text, oids);
        infer_parameter_type_oids_expr(operand, field_types, catalog, oids);
    }
}
