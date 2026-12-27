//! Lookup fields and wildcard exclusions for an alias namespace.

use crate::sql::binder::inference::SourceSchemas;
use crate::sql::binder::{Catalog, CteScope, HashMap, QuerySource};
use crate::sql::ColumnIdentifierPath;
use cassie_runtime::CassieError;

pub(in crate::sql::binder) fn source_identity_positions(
    source: &QuerySource,
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<Vec<usize>, CassieError> {
    Ok(source_schemas_for(source, catalog, scope)?
        .fields
        .iter()
        .enumerate()
        .filter_map(|(index, field)| field.is_row_identity().then_some(index))
        .collect())
}

pub(super) fn wildcard_exclusions(schemas: &SourceSchemas) -> Vec<usize> {
    schemas
        .fields
        .iter()
        .enumerate()
        .filter_map(|(index, field)| field.hidden.then_some(index))
        .collect()
}

pub(super) fn source_schemas_for(
    source: &QuerySource,
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<SourceSchemas, CassieError> {
    let ctes = source_schemas(scope);
    crate::sql::binder::inference::infer_source_schemas(
        source,
        catalog,
        &ctes,
        &HashMap::new(),
        false,
        scope.declared_oids,
        None,
    )
}

pub(super) fn namespace_fields(schemas: &SourceSchemas) -> Vec<(String, String)> {
    schemas
        .fields
        .iter()
        .map(|field| {
            let visible = if field.hidden && !field.lookup_visible {
                format!("\0cassie_hidden_{}", field.physical)
            } else {
                ColumnIdentifierPath::stored_field_key(&field.visible)
            };
            (visible, field.physical.clone())
        })
        .collect()
}

pub(in crate::sql::binder) fn source_schemas(
    scope: &CteScope<'_>,
) -> HashMap<String, crate::types::Schema> {
    scope
        .iter()
        .map(|(name, binding)| {
            (
                name.clone(),
                crate::types::Schema {
                    fields: binding.row_fields.clone(),
                },
            )
        })
        .collect()
}
