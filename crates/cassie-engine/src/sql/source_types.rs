//! Type lookup for visible source namespaces and lowered physical references.

use super::{
    ast, binder, field_type_map, infer_projected_field_types, source_field_type_map, FieldTypeMap,
    HashMap,
};
use crate::catalog::virtual_tableoid;
use crate::types::{FieldSchema, Schema};

mod case_twins;

/// Maps each column a `FROM` source exposes to its declared type. A derived
/// table or CTE (declared in `ctes`) is typed by its own output columns, so a
/// rename such as `txt AS uid` keeps `txt`'s type.
pub(crate) fn source_field_type_map_with_ctes(
    source: &ast::QuerySource,
    ctes: &[ast::CommonTableExpression],
    catalog: &crate::catalog::Catalog,
) -> FieldTypeMap {
    source_field_type_map_with_parameters(source, ctes, catalog, &[])
}

pub(crate) fn source_field_type_map_with_parameters(
    source: &ast::QuerySource,
    ctes: &[ast::CommonTableExpression],
    catalog: &crate::catalog::Catalog,
    parameter_types: &[i32],
) -> FieldTypeMap {
    source_field_type_map_in_scope(source, ctes, catalog, parameter_types, &[])
}

/// [`source_field_type_map_with_parameters`] for a source whose `LATERAL`
/// queries can also read the columns of `outer`, the nearest relations first.
pub(crate) fn source_field_type_map_in_scope(
    source: &ast::QuerySource,
    ctes: &[ast::CommonTableExpression],
    catalog: &crate::catalog::Catalog,
    parameter_types: &[i32],
    outer: &[&FieldTypeMap],
) -> FieldTypeMap {
    // A list that is not bound yet skips no hidden identity by itself.
    let ctes = &binder::written_ctes(ctes, catalog);
    match source {
        ast::QuerySource::Values { rows } => values_field_type_map(rows, parameter_types),

        ast::QuerySource::Aliased {
            source,
            alias,
            column_aliases,
        } => aliased_field_type_map(
            source,
            alias,
            column_aliases,
            ctes,
            catalog,
            parameter_types,
            outer,
        ),
        ast::QuerySource::Collection(collection) => match with_query(source, ctes) {
            Some(query) => {
                source_field_type_map_in_scope(&query, ctes, catalog, parameter_types, outer)
            }
            None => collection_field_type_map(collection, catalog),
        },
        ast::QuerySource::TableSample { source, .. } => {
            source_field_type_map_in_scope(source, ctes, catalog, parameter_types, outer)
        }
        ast::QuerySource::Join { left, right, .. } => {
            join_field_type_map(left, right, ctes, catalog, parameter_types, outer)
        }
        ast::QuerySource::Subquery { select, .. } => {
            if let Some(schema) = binder::derived_source_schema_with_parameters(
                source,
                ctes,
                catalog,
                &HashMap::new(),
                parameter_types,
                lateral_columns(source, outer).as_ref(),
            ) {
                return field_type_map(schema.fields.iter());
            }
            let mut fields = source_field_type_map(&select.source, catalog);
            for cte in &select.ctes {
                if let ast::CteQuery::Simple(statement) = &cte.query {
                    infer_projected_field_types(&statement.statement, catalog, &mut fields);
                }
            }
            fields
        }
        ast::QuerySource::Cte(_) => binder::derived_source_schema_with_parameters(
            source,
            ctes,
            catalog,
            &HashMap::new(),
            parameter_types,
            None,
        )
        .map_or_default(|schema| field_type_map(schema.fields.iter())),
        ast::QuerySource::TableFunction { .. } => binder::wildcard_output_shape_with_parameters(
            source,
            ctes,
            catalog,
            &HashMap::new(),
            parameter_types,
            None,
        )
        .map_or_default(|(fields, _)| {
            fields
                .into_iter()
                .map(|field| (field.name, field.data_type))
                .collect()
        }),
        ast::QuerySource::SingleRow => FieldTypeMap::new(),
    }
}

/// The columns of `outer` for a `LATERAL` query that `source` is. A lateral
/// function is typed where it is bound: a column that is missing here would
/// leave it without any columns.
fn lateral_columns(source: &ast::QuerySource, outer: &[&FieldTypeMap]) -> Option<Schema> {
    if outer.is_empty() || !matches!(source, ast::QuerySource::Subquery { lateral: true, .. }) {
        return None;
    }
    let columns = outer.iter().flat_map(|fields| fields.iter());
    Some(Schema {
        fields: columns
            .map(|(name, data_type)| FieldSchema {
                name: name.clone(),
                data_type: data_type.clone(),
                nullable: true,
            })
            .collect(),
    })
}

/// The columns of an aliased source under their visible and stored names, bare
/// and qualified.
fn aliased_field_type_map(
    source: &ast::QuerySource,
    alias: &str,
    column_aliases: &[String],
    ctes: &[ast::CommonTableExpression],
    catalog: &crate::catalog::Catalog,
    parameter_types: &[i32],
    outer: &[&FieldTypeMap],
) -> FieldTypeMap {
    let column_aliases = &binder::written_list(source, column_aliases, ctes, catalog);
    let bound = with_query(source, ctes);
    let source = bound.as_ref().unwrap_or(source);
    let mut fields = FieldTypeMap::new();
    let mut positions = HashMap::new();
    let qualifier = cassie_binder::aliases::qualifier(alias);
    let visible_qualifier = super::ColumnIdentifierPath::parse(alias)
        .map_or_else(|_| alias.to_owned(), |path| path.namespace_key());
    if let Ok((shape, _)) = binder::wildcard_output_shape_with_parameters(
        source,
        ctes,
        catalog,
        &HashMap::new(),
        parameter_types,
        lateral_columns(source, outer).as_ref(),
    ) {
        for (index, field) in shape.into_iter().enumerate() {
            let visible = column_aliases
                .get(index)
                .cloned()
                .unwrap_or_else(|| super::ColumnIdentifierPath::stored_field_key(&field.name));
            let physical = super::ColumnIdentifierPath::stored_field_key(&field.name);
            super::add_field_type(
                &mut fields,
                &mut positions,
                physical.clone(),
                &field.data_type,
            );
            fields.insert(visible.clone(), field.data_type.clone());
            fields.insert(
                format!("{visible_qualifier}.{visible}"),
                field.data_type.clone(),
            );
            super::add_field_type(
                &mut fields,
                &mut positions,
                format!("{qualifier}.{physical}"),
                &field.data_type,
            );
        }
    } else if column_aliases.is_empty() {
        if let ast::QuerySource::Collection(collection) = source {
            for (field, data_type) in virtual_view_field_type_map(collection) {
                fields.insert(format!("{visible_qualifier}.{field}"), data_type.clone());
                fields.insert(format!("{qualifier}.{field}"), data_type);
            }
        }
    }
    if let Some(field) = virtual_tableoid::source_field(source) {
        fields
            .entry(format!("{visible_qualifier}.{}", field.name))
            .or_insert_with(|| field.data_type.clone());
        fields.insert(
            format!("{qualifier}.{}", field.name),
            field.data_type.clone(),
        );
        fields.entry(field.name).or_insert(field.data_type);
    }
    fields
}

/// The `WITH` query that an unbound name reads, which hides a table.
fn with_query(
    source: &ast::QuerySource,
    ctes: &[ast::CommonTableExpression],
) -> Option<ast::QuerySource> {
    let ast::QuerySource::Collection(path) = source else {
        return None;
    };
    let name = super::cte_identity::reference_name(path)?;
    ctes.iter()
        .any(|cte| cte.name == name)
        .then(|| ast::QuerySource::Cte(name.to_owned()))
}

/// The columns of the source of an `UPDATE` or `DELETE`, a plain table's under
/// its qualified names too.
pub(crate) fn mutation_source_field_type_map(
    source: &ast::QuerySource,
    ctes: &[ast::CommonTableExpression],
    catalog: &crate::catalog::Catalog,
) -> FieldTypeMap {
    let mut fields = source_field_type_map_with_ctes(source, ctes, catalog);
    qualify_source_fields(source, &mut fields);
    fields
}

/// The columns of both sides of a join, where the right side wins a bare name.
fn join_field_type_map(
    left: &ast::QuerySource,
    right: &ast::QuerySource,
    ctes: &[ast::CommonTableExpression],
    catalog: &crate::catalog::Catalog,
    parameter_types: &[i32],
    outer: &[&FieldTypeMap],
) -> FieldTypeMap {
    let mut fields = source_field_type_map_in_scope(left, ctes, catalog, parameter_types, outer);
    qualify_source_fields(left, &mut fields);
    let mut right_fields = {
        let outer: Vec<_> = std::iter::once(&fields)
            .chain(outer.iter().copied())
            .collect();
        source_field_type_map_in_scope(right, ctes, catalog, parameter_types, &outer)
    };
    qualify_source_fields(right, &mut right_fields);
    // The hidden identity of one side must not type a bare `id` that
    // names a declared column of the other.
    let left_alone = holds_identity_alone(left, ctes, catalog);
    let right_alone = holds_identity_alone(right, ctes, catalog);
    if left_alone && !right_alone {
        fields.remove("id");
    }
    if right_alone && !left_alone {
        right_fields.remove("id");
    }
    fields.extend(right_fields);
    case_twins::separate([left, right], ctes, catalog, parameter_types, &mut fields);
    fields
}

/// Whether the only `id` of `source` is the hidden identity of a table that
/// declares none.
fn holds_identity_alone(
    source: &ast::QuerySource,
    ctes: &[ast::CommonTableExpression],
    catalog: &crate::catalog::Catalog,
) -> bool {
    let is_undeclared = |name: &str| {
        catalog
            .get_schema(name)
            .is_some_and(|schema| !schema.declares_id())
    };
    match source {
        ast::QuerySource::Collection(name) => {
            with_query(source, ctes).is_none() && is_undeclared(name)
        }
        ast::QuerySource::Aliased { source, .. } if with_query(source, ctes).is_some() => false,
        // A list that names a column `id` declares one.
        ast::QuerySource::Aliased { column_aliases, .. }
            if column_aliases.iter().any(|name| name == "id") =>
        {
            false
        }
        ast::QuerySource::Aliased { source, .. } => matches!(
            source.as_ref(),
            ast::QuerySource::Collection(name) if is_undeclared(name)
        ),
        ast::QuerySource::TableSample { source, .. } => holds_identity_alone(source, ctes, catalog),
        ast::QuerySource::Join { left, right, .. } => {
            holds_identity_alone(left, ctes, catalog) && holds_identity_alone(right, ctes, catalog)
        }
        _ => false,
    }
}

/// Adds each column of a joined source under its qualified names too, so
/// `t.c` keeps `t`'s type when another join input has a column `c` (a
/// generated source names its output `column1`).
fn qualify_source_fields(source: &ast::QuerySource, fields: &mut FieldTypeMap) {
    let qualifiers = match source {
        ast::QuerySource::Collection(collection) => crate::catalog::qualifier_variants(collection),
        ast::QuerySource::Subquery { alias, .. } => vec![alias.clone()],
        ast::QuerySource::Cte(name) => vec![super::cte_identity::qualifier(name)],
        _ => return,
    };
    let qualified = fields
        .iter()
        .filter(|(key, _)| !key.contains('.'))
        .flat_map(|(key, data_type)| {
            qualifiers.iter().map(move |qualifier| {
                let name = if let Some(slot) = super::projection_slot::ProjectionSlot::parse(key) {
                    super::projection_slot::encode(
                        &format!("{qualifier}.{}", slot.column),
                        slot.occurrence,
                    )
                } else {
                    format!("{qualifier}.{key}")
                };
                (name, data_type.clone())
            })
        })
        .collect::<Vec<_>>();
    fields.extend(qualified);
}

fn collection_field_type_map(collection: &str, catalog: &crate::catalog::Catalog) -> FieldTypeMap {
    if crate::catalog::virtual_views::borrowed_information_schema_tables(collection).is_some() {
        FieldTypeMap::new()
    } else if let Some(schema) = catalog.get_schema(collection) {
        field_type_map(schema.fields.iter())
    } else {
        virtual_view_field_type_map(collection)
    }
}

/// Column types of a virtual view, so a parameter compared with
/// one of its columns (`WHERE oid = $1`) takes that column's type as it does
/// for a table column. Client type introspection depends on this.
fn virtual_view_field_type_map(collection: &str) -> FieldTypeMap {
    let name = collection.trim().to_ascii_lowercase();
    let qualified = if name.contains('.') {
        name
    } else {
        format!("pg_catalog.{name}")
    };
    if !qualified.starts_with("pg_catalog.") && !qualified.starts_with("information_schema.") {
        return FieldTypeMap::new();
    }
    let mut fields: FieldTypeMap = crate::catalog::virtual_views::schema(&qualified)
        .map_or_default(|fields| {
            fields
                .into_iter()
                .map(|(name, data_type)| {
                    (
                        crate::sql::ColumnIdentifierPath::from_field_name(&name).lookup_key(),
                        data_type,
                    )
                })
                .collect()
        });
    if virtual_tableoid::oid(&qualified).is_some() {
        fields.insert(virtual_tableoid::NAME.to_owned(), virtual_tableoid::TYPE);
    }
    fields
}

pub(crate) fn values_field_type_map_with_functions(
    rows: &[Vec<ast::Expr>],
    parameter_types: &[i32],
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
) -> FieldTypeMap {
    binder::values::schema(rows, user_functions, parameter_types).map_or_default(|schema| {
        schema
            .fields
            .into_iter()
            .map(|field| (field.name, field.data_type))
            .collect()
    })
}

fn values_field_type_map(rows: &[Vec<ast::Expr>], parameter_types: &[i32]) -> FieldTypeMap {
    values_field_type_map_with_functions(rows, parameter_types, &HashMap::new())
}
