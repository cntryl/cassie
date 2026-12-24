//! Bind USING cast provenance against the current per-operation schema.
use super::{AlterTableOperation, BindingContext, Catalog, CollectionSchema, IndexDefinition};
use crate::sql::binder::{boolean_contexts, coalesce_results::ResultTypes, temporal_arrays};
use crate::types::FieldSchema;
use cassie_runtime::CassieError;

pub(super) fn bind(
    operation: &mut AlterTableOperation,
    source_table: &str,
    table: &str,
    schema: &CollectionSchema,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let AlterTableOperation::AlterColumnType {
        using, data_type, ..
    } = operation
    else {
        return Ok(());
    };
    let local = super::local_name(table);
    let qualifiers: [&str; 3] = [source_table, table, &local];
    let mut fields = Vec::with_capacity(schema.fields.len() * 4);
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
    let types = ResultTypes::for_source(
        &crate::sql::ast::QuerySource::SingleRow,
        &[],
        catalog,
        context,
    )?
    .with_extra_fields(fields)
    .with_resolved_coalesce_domains(true);
    boolean_contexts::validate_value(using, &types, None, catalog, context)?;
    temporal_arrays::assignment(using, &types, data_type);
    let mut altered = schema.clone();
    super::apply_bound_alter_to_schema(&mut altered, operation);
    check_indexes(table, &altered, catalog, context)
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
