//! Bind USING cast provenance against the current per-operation schema.
use super::{
    AlterTableOperation, BindingContext, Catalog, CollectionSchema, IndexDefinition, ParsedName,
};
use crate::executor::filter::temporal::arrays;
use crate::sql::ast::{CastIdentity, Expr};
use crate::sql::binder::{
    assignment_casts, boolean_contexts, coalesce_results::ResultTypes,
    commands::check_table_expression, temporal_arrays,
};
use crate::types::{DataType, FieldSchema};
use cassie_runtime::{CassieError, DiagnosticError};

/// Refuses a name in the `USING` of `operation` that is not a column of `table`,
/// as `schema` describes it. Its value would be NULL in every row.
pub(super) fn check_names(
    operation: &mut AlterTableOperation,
    table: &str,
    schema: &CollectionSchema,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let AlterTableOperation::AlterColumnType { using, .. } = operation else {
        return Ok(());
    };
    check_table_expression(using, &full_name(table, context), schema)
}

/// `table` with its database and schema. A table of the default schema can be
/// stored under its name alone.
fn full_name(table: &str, context: &BindingContext) -> String {
    let (schema, name) = match super::parse_name(table) {
        Ok(ParsedName::Unqualified(name)) => (crate::catalog::DEFAULT_SCHEMA.to_owned(), name),
        Ok(ParsedName::SchemaQualified { schema, name }) => (schema, name),
        Ok(ParsedName::DatabaseQualified { .. }) | Err(_) => return table.to_owned(),
    };
    super::canonical_relation_name(&context.database, &schema, &name)
}

pub(super) fn bind(
    operation: &mut AlterTableOperation,
    source_table: &str,
    table: &str,
    schema: &CollectionSchema,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    check_names(operation, table, schema, context)?;
    let AlterTableOperation::AlterColumnType {
        field,
        data_type,
        using,
    } = operation
    else {
        return Ok(());
    };
    let mut qualifiers = vec![source_table.to_owned()];
    qualifiers.extend(crate::catalog::qualifier_variants(&full_name(
        table, context,
    )));
    let types = column_types(&qualifiers, schema, catalog, context)?;
    assign(field, data_type, using, &types, catalog, context)?;
    let mut altered = schema.clone();
    super::apply_bound_alter_to_schema(&mut altered, operation);
    check_indexes(table, &altered, catalog, context)
}

/// The value of the column `field` of `schema`, converted to `data_type` as an
/// assignment converts it: what a type change without `USING` writes.
pub(crate) fn assigned_column(
    field: &str,
    data_type: &DataType,
    schema: &CollectionSchema,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<Expr, CassieError> {
    let types = column_types(&[], schema, catalog, context)?;
    let name = crate::sql::ColumnIdentifierPath::from_field_name(field).lookup_key();
    let mut value = Expr::Column(name);
    assign(field, data_type, &mut value, &types, catalog, context)?;
    Ok(value)
}

/// The default `written` of the column `field` with its own type, converted to
/// `data_type` as an assignment converts it. `None` when it is not a constant
/// whose type is known.
pub(crate) fn assigned_default(
    field: &str,
    data_type: &DataType,
    written: &str,
    schema: &CollectionSchema,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<Option<(DataType, Expr)>, CassieError> {
    let Ok(mut value) = crate::sql::parser::parse_expression(written) else {
        return Ok(None);
    };
    let types = column_types(&[], schema, catalog, context)?;
    let Some(source) = types.expression_type(&value) else {
        return Ok(None);
    };
    if assignment_casts::assignable(&source, data_type) {
        assign(field, data_type, &mut value, &types, catalog, context)?;
    }
    Ok(Some((source, value)))
}

/// The types of the columns of `schema`, also behind each of the `qualifiers`.
fn column_types(
    qualifiers: &[String],
    schema: &CollectionSchema,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<ResultTypes, CassieError> {
    let mut fields = Vec::with_capacity(schema.fields.len() * (qualifiers.len() + 1));
    for field in &schema.fields {
        let key = crate::sql::ColumnIdentifierPath::from_field_name(&field.name).lookup_key();
        fields.push(FieldSchema {
            name: key.clone(),
            data_type: field.data_type.clone(),
            nullable: true,
        });
        for qualifier in qualifiers {
            fields.push(FieldSchema {
                name: format!("{qualifier}.{key}"),
                data_type: field.data_type.clone(),
                nullable: true,
            });
        }
    }
    Ok(ResultTypes::for_source(
        &crate::sql::ast::QuerySource::SingleRow,
        &[],
        catalog,
        context,
    )?
    .with_extra_fields(fields)
    .with_resolved_coalesce_domains(true))
}

/// Binds `value` and casts it to `data_type`, the type of the column `field`.
fn assign(
    field: &str,
    data_type: &DataType,
    value: &mut Expr,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    coerce_to_column(field, data_type, value, types)?;
    boolean_contexts::validate_value(value, types, None, catalog, context)?;
    temporal_arrays::assignment(value, types, data_type);
    Ok(())
}

/// Casts the value of `using` to the column type, as an assignment does.
/// PostgreSQL decides from the types alone, so it refuses a type without such a
/// cast even for an empty table.
fn coerce_to_column(
    field: &str,
    data_type: &DataType,
    using: &mut Expr,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    let Some(source) = types.expression_type(using) else {
        return Ok(());
    };
    let target = data_type.flattened();
    // An untyped literal is read as the column type.
    let untyped = matches!(using, Expr::StringLiteral(_));
    if !untyped && source != DataType::Null && !assignment_casts::assignable(&source, data_type) {
        // The types of other expressions are inferred, not proven.
        return match &*using {
            Expr::Column(_)
            | Expr::Cast { .. }
            | Expr::IntegerLiteral(_)
            | Expr::NumericLiteral(_)
            | Expr::NumberLiteral(_)
            | Expr::BoolLiteral(_) => Err(refused(field, data_type, using)),
            _ => Ok(()),
        };
    }
    // The type of an expression does not prove that its values keep to the
    // modifier of the column type.
    if source == DataType::Null
        || (source.flattened() == target && !assignment_casts::has_modifier(data_type))
        || matches!(
            target,
            DataType::Vector(_) | DataType::Composite(_) | DataType::Enum(_)
        )
    {
        return Ok(());
    }
    // A cast to a length would cut a long value off or pad a short one. The
    // column refuses it instead, when the value is stored.
    let cast_to = assignment_casts::without_lengths(data_type);
    let source_type = if arrays::converts(&source, data_type) {
        Some(source)
    } else {
        assignment_casts::timestamp_array(&source)
            .then(|| DataType::Array(Box::new(DataType::Timestamp)))
    };
    let value = std::mem::replace(using, Expr::Null);
    *using = Expr::Cast {
        expr: Box::new(value),
        data_type: cast_to,
        source_type,
        identity: CastIdentity::Scalar,
    };
    Ok(())
}

fn refused(field: &str, data_type: &DataType, using: &Expr) -> CassieError {
    let name = data_type.type_name();
    let diagnostic = match using {
        Expr::Column(column)
            if crate::sql::ColumnIdentifierPath::matches_stored_field(column, field) =>
        {
            DiagnosticError::new(
                "42804",
                format!("column \"{field}\" cannot be cast automatically to type {name}"),
            )
            .with_hint(format!(
                "You might need to specify \"USING {column}::{name}\"."
            ))
        }
        _ => DiagnosticError::new(
            "42804",
            format!(
                "result of USING clause for column \"{field}\" cannot be cast automatically to type {name}"
            ),
        )
        .with_hint("You might need to add an explicit cast.".to_string()),
    };
    diagnostic.into()
}

/// Fails when an index of `table` cannot compute its keys from the types of
/// `altered`, the columns as this action and the ones before it leave them.
fn check_indexes(
    table: &str,
    altered: &CollectionSchema,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let Some(stored) = catalog.get_schema(table) else {
        return Ok(());
    };
    // An earlier action of the statement drops an index with one of these, or
    // gives it another name for the column. The rewrite checks every index again.
    let removed = stored
        .fields
        .iter()
        .filter(|field| altered.fields.iter().all(|kept| kept.name != field.name))
        .collect::<Vec<_>>();
    for index in catalog.list_indexes(table) {
        let is_checked = index.is_evaluated()
            && !index.is_outdated()
            && !removed
                .iter()
                .any(|field| index.references_field(&field.name));
        if is_checked {
            IndexDefinition::with_types(&index, &stored, altered, catalog, context)?;
        }
    }
    Ok(())
}
