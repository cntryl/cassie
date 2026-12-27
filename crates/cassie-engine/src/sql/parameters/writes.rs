//! The parameters of `INSERT`, `UPDATE` and `DELETE`.

use super::array_elements;
use super::inference::{
    infer_assignment_parameter_type_oids, infer_parameter_type_from_expected_expr,
    infer_parameter_type_from_write_target_expr, infer_parameter_type_oids_expr,
    infer_parameter_type_oids_query, infer_select_item_parameter_type_oids,
    infer_select_parameter_type_oids,
};
use super::ParameterInference;
use crate::sql::{ast, field_type_for_column, field_type_map};
use crate::types::DataType;
use cassie_catalog::FieldMeta;
use std::collections::HashMap;

pub(super) fn infer_insert_parameter_type_oids(
    statement: &ast::InsertStatement,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    if !oids.check() {
        return;
    }
    if oids.is_empty() {
        return;
    }
    let Some(schema) = oids.mutation_target_schema(catalog, &statement.table) else {
        return;
    };
    let mut fields = if statement.columns.is_empty() {
        schema.fields.clone()
    } else {
        statement
            .columns
            .iter()
            .filter_map(|column| {
                schema
                    .fields
                    .iter()
                    .find(|field| {
                        crate::sql::ColumnIdentifierPath::parse(column)
                            .is_ok_and(|reference| reference.matches_field_name(&field.name))
                    })
                    .cloned()
            })
            .collect::<Vec<_>>()
    };
    for target in &statement.array_targets {
        let Some(field) = fields.get_mut(target.assignment_index) else {
            continue;
        };
        let DataType::Array(element) = &field.data_type else {
            continue;
        };
        if target
            .subscripts
            .iter()
            .all(|subscript| matches!(subscript, ast::ArraySubscript::Index(_)))
        {
            field.data_type = element.as_ref().clone();
        }
    }
    let field_types = field_type_map(fields.iter());

    match &statement.source {
        ast::InsertSource::Values(rows) => {
            for row in rows {
                for (expr, field) in row.iter().zip(fields.iter()) {
                    infer_parameter_type_from_write_target_expr(
                        expr,
                        &field.data_type,
                        &field_types,
                        catalog,
                        oids,
                    );
                }
            }
        }
        ast::InsertSource::Select(select) => {
            infer_insert_select_boolean_parameter_type_oids(select, &fields, oids);
            infer_select_parameter_type_oids(select, catalog, oids);
            // What the query itself says about a parameter comes first.
            infer_inserted_output_parameter_type_oids(select, &fields, oids);
        }
    }
    for target in &statement.array_targets {
        infer_insert_subscript_parameter_types(
            &target.subscripts,
            &field_type_map(schema.fields.iter()),
            catalog,
            oids,
        );
    }

    if let Some(conflict) = &statement.on_conflict {
        let schema_fields = field_type_map(schema.fields.iter());
        if let ast::InsertConflictAction::DoUpdate {
            assignments,
            filter,
            ..
        } = &conflict.action
        {
            infer_assignment_parameter_type_oids(assignments, &schema_fields, catalog, oids);
            for assignment in &conflict.update_row_subqueries {
                infer_parameter_type_oids_query(&assignment.query.statement, catalog, oids);
            }

            if let Some(filter) = filter {
                infer_parameter_type_from_expected_expr(filter, &DataType::Boolean, oids);
                infer_parameter_type_oids_expr(filter, &schema_fields, catalog, oids);
            }
        }
    }
    for item in &statement.returning {
        infer_select_item_parameter_type_oids(
            item,
            &field_type_map(schema.fields.iter()),
            catalog,
            oids,
        );
    }
}

fn infer_insert_subscript_parameter_types(
    subscripts: &[ast::ArraySubscript],
    fields: &HashMap<String, DataType>,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    for subscript in subscripts {
        match subscript {
            ast::ArraySubscript::Index(index) => {
                infer_parameter_type_from_expected_expr(index, &DataType::Int, oids);
                infer_parameter_type_oids_expr(index, fields, catalog, oids);
            }
            ast::ArraySubscript::Slice { lower, upper } => {
                for bound in lower.iter().chain(upper) {
                    infer_parameter_type_from_expected_expr(bound, &DataType::Int, oids);
                    infer_parameter_type_oids_expr(bound, fields, catalog, oids);
                }
            }
        }
    }
}

fn infer_insert_select_boolean_parameter_type_oids(
    select: &ast::SelectStatement,
    fields: &[FieldMeta],
    oids: &mut ParameterInference,
) {
    if !oids.check() {
        return;
    }
    // A wildcard can expand to several slots; leave its output mapping to the binder.
    let positional = select.projection.len() <= fields.len()
        && !select.projection.iter().any(|item| {
            matches!(item, ast::SelectItem::Wildcard)
                || matches!(item, ast::SelectItem::Column { name, .. } if name.ends_with('*'))
        });
    if positional {
        for (item, field) in select.projection.iter().zip(fields) {
            if let ast::SelectItem::Expr { expr, .. } = item {
                if field.data_type == DataType::Boolean {
                    infer_parameter_type_from_expected_expr(expr, &field.data_type, oids);
                }
            }
        }
    }
    if let Some(set) = &select.set {
        infer_insert_select_boolean_parameter_type_oids(&set.right, fields, oids);
    }
}

/// A parameter that is itself a column of the inserted query takes the type of
/// the column it is written to. `DISTINCT` and set operations compare rows, so
/// there `PostgreSQL` gives it a type before that. So does an array that is a
/// column of the query.
fn infer_inserted_output_parameter_type_oids(
    select: &ast::SelectStatement,
    fields: &[FieldMeta],
    oids: &mut ParameterInference,
) {
    // A wildcard can expand to several slots; leave its output mapping to the binder.
    if select.set.is_some()
        || select.distinct
        || !select.distinct_on.is_empty()
        || select.projection.iter().any(|item| {
            matches!(item, ast::SelectItem::Wildcard)
                || matches!(item, ast::SelectItem::Column { name, .. } if name.ends_with('*'))
        })
    {
        return;
    }
    for (item, field) in select.projection.iter().zip(fields) {
        match item {
            ast::SelectItem::Expr {
                expr: expr @ ast::Expr::Param(_),
                ..
            } => infer_parameter_type_from_expected_expr(expr, &field.data_type, oids),
            // `ARRAY[...]`, which is a call in a select list.
            ast::SelectItem::Function { function, .. }
                if function.name == ast::ARRAY_CONSTRUCTOR_FUNCTION =>
            {
                array_elements::infer_expected(function, &field.data_type, oids);
            }
            _ => {}
        }
    }
}

pub(super) fn infer_update_parameter_type_oids(
    statement: &ast::UpdateStatement,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    if !oids.check() {
        return;
    }
    let Some(schema) = oids.mutation_target_schema(catalog, &statement.table) else {
        return;
    };
    super::mutation_sources::infer(statement.from.as_ref(), catalog, oids);
    let field_types = super::mutation_sources::field_types(
        &schema.fields,
        statement.from.as_ref(),
        catalog,
        oids,
    );
    for (index, (field, expression)) in statement.assignments.iter().enumerate() {
        let expected = field_type_for_column(&field_types, field).and_then(|field_type| {
            statement
                .array_targets
                .iter()
                .find(|target| target.assignment_index == index)
                .map_or(Some(field_type), |target| {
                    let DataType::Array(element_type) = field_type else {
                        return None;
                    };
                    if target
                        .subscripts
                        .iter()
                        .any(|subscript| matches!(subscript, ast::ArraySubscript::Slice { .. }))
                    {
                        Some(field_type)
                    } else {
                        Some(element_type.as_ref())
                    }
                })
        });
        if let Some(expected) = expected {
            infer_parameter_type_from_write_target_expr(
                expression,
                expected,
                &field_types,
                catalog,
                oids,
            );
        } else {
            infer_parameter_type_oids_expr(expression, &field_types, catalog, oids);
        }
        if let Some(target) = statement
            .array_targets
            .iter()
            .find(|target| target.assignment_index == index)
        {
            for subscript in &target.subscripts {
                match subscript {
                    ast::ArraySubscript::Index(index) => {
                        infer_parameter_type_from_expected_expr(index, &DataType::Int, oids);
                        infer_parameter_type_oids_expr(index, &field_types, catalog, oids);
                    }
                    ast::ArraySubscript::Slice { lower, upper } => {
                        for bound in lower.iter().chain(upper) {
                            infer_parameter_type_from_expected_expr(bound, &DataType::Int, oids);
                            infer_parameter_type_oids_expr(bound, &field_types, catalog, oids);
                        }
                    }
                }
            }
        }
    }
    for assignment in &statement.row_subqueries {
        infer_parameter_type_oids_query(&assignment.query.statement, catalog, oids);
    }
    if let Some(filter) = &statement.filter {
        infer_parameter_type_from_expected_expr(filter, &DataType::Boolean, oids);
        infer_parameter_type_oids_expr(filter, &field_types, catalog, oids);
    }
    for item in &statement.returning {
        infer_select_item_parameter_type_oids(item, &field_types, catalog, oids);
    }
}

pub(super) fn infer_delete_parameter_type_oids(
    statement: &ast::DeleteStatement,
    catalog: &crate::catalog::Catalog,
    oids: &mut ParameterInference,
) {
    if !oids.check() {
        return;
    }
    let Some(schema) = oids.mutation_target_schema(catalog, &statement.table) else {
        return;
    };
    super::mutation_sources::infer(statement.using.as_ref(), catalog, oids);
    let field_types = super::mutation_sources::field_types(
        &schema.fields,
        statement.using.as_ref(),
        catalog,
        oids,
    );
    if let Some(filter) = &statement.filter {
        infer_parameter_type_from_expected_expr(filter, &DataType::Boolean, oids);
        infer_parameter_type_oids_expr(filter, &field_types, catalog, oids);
    }
    for item in &statement.returning {
        infer_select_item_parameter_type_oids(item, &field_types, catalog, oids);
    }
}
