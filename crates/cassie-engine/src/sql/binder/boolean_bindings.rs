//! Applies parameter provenance and final result domains to an owned bound AST.

use super::coalesce_results::ResultTypes;
use super::{
    boolean_contexts, BindingContext, Catalog, Expr, ParsedStatement, QuerySource, QueryStatement,
    SelectItem,
};
use crate::sql::ast::{IdentifierPath, InsertConflictAction, InsertStatement, MutationSource};
use crate::types::FieldSchema;
use cassie_runtime::CassieError;

pub(crate) fn bind_boolean_parameters(
    statement: &mut ParsedStatement,
    catalog: &Catalog,
    context: &BindingContext,
    parameter_types: &[i32],
) -> Result<(), CassieError> {
    match &mut statement.statement {
        QueryStatement::Select(select) => {
            let types = ResultTypes::for_source_with_parameters(
                &select.source,
                &select.ctes,
                catalog,
                context,
                parameter_types,
            )?
            .with_resolved_coalesce_domains(true);
            boolean_contexts::validate_select_with_types(select, &types, catalog, context)?;
        }
        QueryStatement::Insert(insert) => {
            bind_insert(insert, catalog, context, parameter_types)?;
        }
        QueryStatement::Update(update) => {
            let types = mutation_types(
                (&update.table, update.alias.as_deref(), update.from.as_ref()),
                catalog,
                context,
                parameter_types,
            )?
            .with_resolved_coalesce_domains(true);
            validate_assignments(
                &mut update.assignments,
                &update.table,
                &types,
                catalog,
                context,
            )?;
            if let Some(filter) = &mut update.filter {
                boolean_contexts::validate_predicate(
                    filter,
                    &types,
                    "UPDATE WHERE",
                    catalog,
                    context,
                )?;
            }
            validate_items(&mut update.returning, &types, catalog, context)?;
        }
        QueryStatement::Delete(delete) => {
            let types = mutation_types(
                (
                    &delete.table,
                    delete.alias.as_deref(),
                    delete.using.as_ref(),
                ),
                catalog,
                context,
                parameter_types,
            )?
            .with_resolved_coalesce_domains(true);
            if let Some(filter) = &mut delete.filter {
                boolean_contexts::validate_predicate(
                    filter,
                    &types,
                    "DELETE WHERE",
                    catalog,
                    context,
                )?;
            }
            validate_items(&mut delete.returning, &types, catalog, context)?;
        }
        QueryStatement::Explain(explain) => {
            bind_boolean_parameters(&mut explain.statement, catalog, context, parameter_types)?;
        }
        _ => {}
    }
    Ok(())
}

fn bind_insert(
    insert: &mut InsertStatement,
    catalog: &Catalog,
    context: &BindingContext,
    parameter_types: &[i32],
) -> Result<(), CassieError> {
    super::commands::bind_insert_boolean_parameters(insert, catalog, context, parameter_types)?;
    let types = table_types(&insert.table, catalog, context, parameter_types)?;
    if let Some(conflict) = &mut insert.on_conflict {
        if let InsertConflictAction::DoUpdate {
            assignments,
            filter,
            ..
        } = &mut conflict.action
        {
            let schema = catalog
                .get_schema(&insert.table)
                .ok_or_else(|| CassieError::CollectionNotFound(insert.table.to_string()))?;
            let conflict_types = table_types(&insert.table, catalog, context, parameter_types)?
                .with_excluded_fields(&schema);
            validate_assignments(
                assignments,
                &insert.table,
                &conflict_types,
                catalog,
                context,
            )?;
            if let Some(filter) = filter {
                boolean_contexts::validate_predicate(
                    filter,
                    &conflict_types,
                    "ON CONFLICT WHERE",
                    catalog,
                    context,
                )?;
            }
        }
    }
    validate_items(&mut insert.returning, &types, catalog, context)?;
    Ok(())
}

/// The types of the columns that an `UPDATE` or `DELETE` of a table can name,
/// by the alias of the table and with the columns of its joined source.
pub(super) fn mutation_types(
    (table, alias, source): (&IdentifierPath, Option<&str>, Option<&MutationSource>),
    catalog: &Catalog,
    context: &BindingContext,
    parameter_types: &[i32],
) -> Result<ResultTypes, CassieError> {
    let mut target = QuerySource::Collection(table.clone());
    let name = crate::catalog::local_name(table);
    if let Some(alias) = alias.filter(|alias| !alias.eq_ignore_ascii_case(&name)) {
        target = QuerySource::Aliased {
            source: Box::new(target),
            alias: alias.to_string(),
            column_aliases: Vec::new(),
        };
    }
    let types =
        ResultTypes::for_source_with_parameters(&target, &[], catalog, context, parameter_types)?;
    let fields = source.map_or(&[][..], |source| source.fields.as_slice());
    Ok(types
        .with_extra_fields(
            fields
                .iter()
                .map(|field| FieldSchema {
                    name: field.qualified_name(),
                    data_type: field.data_type.clone(),
                    nullable: true,
                })
                .collect(),
        )
        .with_bare_source_fields(fields))
}

fn table_types(
    table: &crate::sql::ast::IdentifierPath,
    catalog: &Catalog,
    context: &BindingContext,
    parameter_types: &[i32],
) -> Result<ResultTypes, CassieError> {
    ResultTypes::for_source_with_parameters(
        &QuerySource::Collection(table.clone()),
        &[],
        catalog,
        context,
        parameter_types,
    )
    .map(|types| types.with_resolved_coalesce_domains(true))
}

fn validate_assignments(
    assignments: &mut [(String, Expr)],
    table: &crate::sql::ast::IdentifierPath,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let schema = catalog
        .get_schema(table)
        .ok_or_else(|| CassieError::CollectionNotFound(table.to_string()))?;
    for (name, expression) in assignments {
        let expected = schema
            .fields
            .iter()
            .find(|field| field.name == *name)
            .map(|field| &field.data_type);
        boolean_contexts::validate_value(expression, types, expected, catalog, context)?;
    }
    Ok(())
}

pub(super) fn validate_items(
    items: &mut [SelectItem],
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    for item in items {
        match item {
            SelectItem::Expr { expr, .. } => {
                boolean_contexts::validate_value(expr, types, None, catalog, context)?;
            }
            SelectItem::Function { function, .. } => {
                super::typed_constants::rewrite_arguments(function, types, catalog)?;
                for argument in function.expressions_mut() {
                    boolean_contexts::validate_value(argument, types, None, catalog, context)?;
                }
                super::coalesce_coercion::coerce_function(function, types);
                boolean_contexts::type_support_arguments(function, types);
                boolean_contexts::validate_boolean_aggregate(function, types)?;
            }
            SelectItem::WindowFunction { function, .. } => {
                for expression in function
                    .args
                    .iter_mut()
                    .chain(function.filter.as_deref_mut())
                    .chain(&mut function.partition_by)
                    .chain(function.order_by.iter_mut().map(|order| &mut order.expr))
                {
                    boolean_contexts::validate_value(expression, types, None, catalog, context)?;
                }
                super::window_aggregates::validate(function, types)?;
            }
            SelectItem::Wildcard | SelectItem::Column { .. } => {}
        }
    }
    Ok(())
}
