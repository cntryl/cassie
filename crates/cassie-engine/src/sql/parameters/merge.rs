//! The parameters of `MERGE`, typed in the order PostgreSQL reads the
//! statement: the `WITH` list, the source, `ON`, each `WHEN` clause and
//! `RETURNING`.

use super::inference::{
    infer_assignment_parameter_type_oids, infer_parameter_type_from_expected_expr,
    infer_parameter_type_from_write_target_expr, infer_parameter_type_oids_expr,
    infer_parameter_type_oids_query, infer_select_item_parameter_type_oids,
};
use super::ParameterInference;
use crate::catalog::Catalog;
use crate::sql::ast::{Expr, MergeAction, MergeMatch, MergeStatement};
use crate::sql::source_types::mutation_source_field_type_map;
use crate::sql::{field_type_for_column, field_type_map, FieldTypeMap};
use crate::types::DataType;
use cassie_catalog::CollectionSchema;

pub(super) fn infer(statement: &MergeStatement, catalog: &Catalog, oids: &mut ParameterInference) {
    if !oids.check() || oids.is_empty() {
        return;
    }
    super::with_queries::enter_write(&statement.ctes, catalog, oids);
    let Some(schema) = oids.mutation_target_schema(catalog, &statement.table) else {
        return;
    };
    super::mutation_sources::infer(Some(&statement.source), catalog, oids);
    // A `WHEN` clause sees the rows it has: both, the source's or the target's.
    let target = field_type_map(schema.fields.iter());
    let source =
        mutation_source_field_type_map(&statement.source.source, &oids.with_queries, catalog);
    let joined = super::mutation_sources::field_types(
        &schema.fields,
        Some(&statement.source),
        catalog,
        oids,
    );
    infer_condition(&statement.on, &joined, catalog, oids);
    for clause in &statement.clauses {
        let fields = match clause.kind {
            MergeMatch::Matched => &joined,
            MergeMatch::NotMatchedByTarget => &source,
            MergeMatch::NotMatchedBySource => &target,
        };
        if let Some(condition) = &clause.condition {
            infer_condition(condition, fields, catalog, oids);
        }
        match &clause.action {
            MergeAction::Update {
                assignments,
                row_subqueries,
            } => {
                infer_assignment_parameter_type_oids(assignments, fields, catalog, oids);
                for assignment in row_subqueries {
                    infer_parameter_type_oids_query(&assignment.query.statement, catalog, oids);
                }
            }
            MergeAction::Insert {
                columns,
                values: Some(values),
                ..
            } => infer_inserted((columns, values), &schema, fields, catalog, oids),
            MergeAction::Insert { values: None, .. }
            | MergeAction::Delete
            | MergeAction::DoNothing => {}
        }
    }
    for item in &statement.returning {
        infer_select_item_parameter_type_oids(item, &joined, catalog, oids);
    }
}

fn infer_condition(
    condition: &Expr,
    fields: &FieldTypeMap,
    catalog: &Catalog,
    oids: &mut ParameterInference,
) {
    infer_parameter_type_from_expected_expr(condition, &DataType::Boolean, oids);
    infer_parameter_type_oids_expr(condition, fields, catalog, oids);
}

/// A value takes the type of the column it fills; without a column list the
/// values fill the first columns of the table.
fn infer_inserted(
    (columns, values): (&[String], &[Expr]),
    schema: &CollectionSchema,
    fields: &FieldTypeMap,
    catalog: &Catalog,
    oids: &mut ParameterInference,
) {
    let target = field_type_map(schema.fields.iter());
    for (position, value) in values.iter().enumerate() {
        let expected = if columns.is_empty() {
            schema.fields.get(position).map(|field| &field.data_type)
        } else {
            columns
                .get(position)
                .and_then(|column| field_type_for_column(&target, column))
        };
        if let Some(expected) = expected {
            infer_parameter_type_from_write_target_expr(value, expected, fields, catalog, oids);
        } else {
            infer_parameter_type_oids_expr(value, fields, catalog, oids);
        }
    }
}
