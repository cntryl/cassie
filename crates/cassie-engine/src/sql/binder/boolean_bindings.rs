//! Applies parameter provenance and final result domains to an owned bound AST.

use super::coalesce_results::ResultTypes;
use super::{
    boolean_contexts, BindingContext, Catalog, CollectionSchema, Expr, ParsedStatement,
    QuerySource, QueryStatement, SelectItem,
};
use crate::sql::ast::{
    IdentifierPath, InsertConflictAction, InsertStatement, MergeAction, MergeStatement,
    MutationSource, MutationSourceField, ReturningAliases, UpdateTarget, MERGE_ACTION_COLUMN,
};
use crate::types::{DataType, FieldSchema};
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
                &update.array_targets,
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
            if !update.returning.is_empty() {
                let images = (&update.table, update.returning_aliases.as_ref(), false);
                let types = returning_types(types, images, catalog)?;
                validate_items(&mut update.returning, &types, catalog, context)?;
            }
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
            if !delete.returning.is_empty() {
                let images = (&delete.table, delete.returning_aliases.as_ref(), false);
                let types = returning_types(types, images, catalog)?;
                validate_items(&mut delete.returning, &types, catalog, context)?;
            }
        }
        QueryStatement::Merge(merge) if !parameter_types.is_empty() => {
            bind_merge_parameters(merge, catalog, context, parameter_types)?;
        }
        QueryStatement::Explain(explain) => {
            bind_boolean_parameters(&mut explain.statement, catalog, context, parameter_types)?;
        }
        _ => {}
    }
    Ok(())
}

fn bind_merge_parameters(
    merge: &mut MergeStatement,
    catalog: &Catalog,
    context: &BindingContext,
    parameter_types: &[i32],
) -> Result<(), CassieError> {
    refresh_mutation_source_types(&mut merge.source, catalog, context, parameter_types)?;
    let types = mutation_types(
        (&merge.table, merge.alias.as_deref(), Some(&merge.source)),
        catalog,
        context,
        parameter_types,
    )?
    .with_resolved_coalesce_domains(true);
    boolean_contexts::validate_predicate(&mut merge.on, &types, "MERGE ON", catalog, context)?;

    let source = source_types(&merge.source, catalog, context, parameter_types)?
        .with_resolved_coalesce_domains(true);
    let schema = catalog
        .get_schema(&merge.table)
        .ok_or_else(|| CassieError::CollectionNotFound(merge.table.to_string()))?;
    let table = merge.table.to_string();
    for clause in &mut merge.clauses {
        if let Some(condition) = &mut clause.condition {
            boolean_contexts::validate_predicate(
                condition,
                &types,
                "MERGE WHEN",
                catalog,
                context,
            )?;
        }
        match &mut clause.action {
            MergeAction::Update {
                assignments,
                row_subqueries,
            } => {
                validate_assignments(assignments, &[], &merge.table, &types, catalog, context)?;
                for row in row_subqueries {
                    boolean_contexts::validate_nested_statement(
                        &mut row.query,
                        &types,
                        true,
                        catalog,
                        context,
                    )?;
                }
            }
            MergeAction::Insert {
                columns, values, ..
            } => {
                super::commands::bind_merge_insert(
                    columns,
                    values.as_mut(),
                    (&schema, &table),
                    &source,
                    catalog,
                    context,
                )?;
            }
            MergeAction::Delete | MergeAction::DoNothing => {}
        }
    }
    if !merge.returning.is_empty() {
        let types = returning_types(
            types,
            (&merge.table, merge.returning_aliases.as_ref(), true),
            catalog,
        )?;
        validate_items(&mut merge.returning, &types, catalog, context)?;
    }
    Ok(())
}

fn refresh_mutation_source_types(
    source: &mut MutationSource,
    catalog: &Catalog,
    context: &BindingContext,
    parameter_types: &[i32],
) -> Result<(), CassieError> {
    let Some(query) = source.query.as_deref_mut() else {
        return Ok(());
    };
    let types = ResultTypes::for_source_with_parameters(
        &query.source,
        &query.ctes,
        catalog,
        context,
        parameter_types,
    )?
    .with_resolved_coalesce_domains(true);
    boolean_contexts::validate_select_with_types(query, &types, catalog, context)?;
    for (field, item) in source.fields.iter_mut().zip(&query.projection) {
        let SelectItem::Column { name, .. } = item else {
            continue;
        };
        if let Some(data_type) = types.expression_type(&Expr::Column(name.clone())) {
            field.data_type = data_type;
        }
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
                &[],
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
    let types = if insert.returning_aliases.is_some() {
        returning_types(
            types,
            (&insert.table, insert.returning_aliases.as_ref(), false),
            catalog,
        )?
    } else {
        types
    };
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
    let types = types.of_write(source.is_none_or(source_reads_relations));
    Ok(with_source_fields(types, fields))
}

fn source_reads_relations(source: &MutationSource) -> bool {
    let ctes = source.query.as_ref().map(|query| query.ctes.as_slice());
    super::array_assignment::reads_relations(&source.source, &|name| {
        ctes.is_some_and(|ctes| ctes.iter().any(|cte| cte.name == name))
    })
}

/// The types of the columns that a clause of `MERGE` can name for a source row
/// without a target row.
pub(super) fn source_types(
    source: &MutationSource,
    catalog: &Catalog,
    context: &BindingContext,
    parameter_types: &[i32],
) -> Result<ResultTypes, CassieError> {
    let ctes = source
        .query
        .as_ref()
        .map_or(&[][..], |query| query.ctes.as_slice());
    let types = ResultTypes::for_source_with_parameters(
        &QuerySource::SingleRow,
        ctes,
        catalog,
        context,
        parameter_types,
    )?
    .of_write(source_reads_relations(source));
    let untyped =
        super::outer_refs::untyped_nulls::source_columns(&source.source, ctes, (catalog, context));
    Ok(with_source_fields(types, &source.fields).with_untyped_nulls(untyped))
}

fn with_source_fields(types: ResultTypes, fields: &[MutationSourceField]) -> ResultTypes {
    types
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
        .with_bare_source_fields(fields)
}

/// `types` with the columns of the row before and after the write, which
/// `RETURNING` can name.
pub(super) fn returning_types(
    types: ResultTypes,
    (table, aliases, merge): (&IdentifierPath, Option<&ReturningAliases>, bool),
    catalog: &Catalog,
) -> Result<ResultTypes, CassieError> {
    let schema = catalog
        .get_schema(table)
        .ok_or_else(|| CassieError::CollectionNotFound(table.to_string()))?;
    Ok(with_row_images(types, &schema, aliases, merge))
}

/// `types` with the fields a mutation row carries beyond its relations.
pub(super) fn with_row_images(
    types: ResultTypes,
    schema: &CollectionSchema,
    aliases: Option<&ReturningAliases>,
    merge: bool,
) -> ResultTypes {
    let default_aliases = ReturningAliases::default();
    let named = aliases.unwrap_or(&default_aliases);
    types
        .with_row_image(&named.old, schema)
        .with_row_image(&named.new, schema)
        .with_extra_fields(row_image_fields(schema, aliases, merge))
}

/// Fields a mutation row carries beyond its relations.
pub(super) fn row_image_fields(
    schema: &CollectionSchema,
    aliases: Option<&ReturningAliases>,
    merge: bool,
) -> Vec<FieldSchema> {
    let mut fields = Vec::new();
    if merge {
        fields.push(FieldSchema {
            name: MERGE_ACTION_COLUMN.to_string(),
            data_type: DataType::Text,
            nullable: false,
        });
    }
    let default_aliases = ReturningAliases::default();
    let aliases = aliases.unwrap_or(&default_aliases);
    for qualifier in [&aliases.old, &aliases.new] {
        for field in &schema.fields {
            fields.push(FieldSchema {
                name: format!(
                    "{qualifier}.{}",
                    crate::sql::ColumnIdentifierPath::from_field_name(&field.name).lookup_key()
                ),
                data_type: field.data_type.clone(),
                nullable: true,
            });
        }
    }
    fields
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
    targets: &[UpdateTarget],
    table: &crate::sql::ast::IdentifierPath,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let schema = catalog
        .get_schema(table)
        .ok_or_else(|| CassieError::CollectionNotFound(table.to_string()))?;
    for (index, (name, expression)) in assignments.iter_mut().enumerate() {
        let expected = schema
            .fields
            .iter()
            .find(|field| field.name == *name)
            .map(|field| super::array_assignment::destination(&field.data_type, targets, index));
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
        super::function_casts::lower_item(item, types)?;
        match item {
            SelectItem::Expr { expr, .. } => {
                boolean_contexts::validate_value(expr, types, None, catalog, context)?;
            }
            SelectItem::Function { function, .. } => {
                boolean_contexts::known_signatures::require(function, types)?;
                super::typed_constants::rewrite_arguments(function, types, catalog)?;
                for argument in function.expressions_mut() {
                    boolean_contexts::validate_value(argument, types, None, catalog, context)?;
                }
                super::coalesce_coercion::coerce_function(function, types)?;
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
