//! The authoritative SQL shape of every relation source.
//!
//! A source column has one visible SQL name, one physical row key and one set
//! of relation qualifiers. Output schemas and expression-lookup schemas are
//! projections of that shape; they must not independently invent identities or
//! column spellings.
use super::{infer_select_schema_with_outer, relation_output_schema};
use super::{Catalog, DataType, FieldSchema, HashMap, QuerySource, Schema};
use cassie_runtime::CassieError;

#[derive(Clone, Debug)]
pub(super) struct SourceField {
    pub(super) visible: String,
    pub(super) physical: String,
    pub(super) hidden: bool,
    pub(super) qualifiers: Vec<String>,
    pub(super) data_type: DataType,
    pub(super) nullable: bool,
}

impl SourceField {
    fn from_field(field: FieldSchema, qualifiers: Vec<String>) -> Self {
        let physical = crate::sql::ColumnIdentifierPath::stored_field_key(&field.name);
        Self {
            visible: field.name,
            physical,
            hidden: false,
            qualifiers,
            data_type: field.data_type,
            nullable: field.nullable,
        }
    }

    fn output(&self) -> Option<FieldSchema> {
        (!self.hidden).then(|| FieldSchema {
            name: self.visible.clone(),
            data_type: self.data_type.clone(),
            nullable: self.nullable,
        })
    }
}

pub(super) struct SourceSchemas {
    pub(super) fields: Vec<SourceField>,
    pub(super) output: Schema,
    pub(super) lookup: Schema,
}

impl SourceSchemas {
    fn new(fields: Vec<SourceField>, qualify: bool) -> Self {
        let output = Schema {
            fields: fields.iter().filter_map(SourceField::output).collect(),
        };
        let lookup = lookup_schema(&fields, qualify);
        Self {
            fields,
            output,
            lookup,
        }
    }
}

pub(in crate::sql::binder) fn infer_source_schema_with_parameters(
    source: &QuerySource,
    catalog: &Catalog,
    cte_schemas: &HashMap<String, Schema>,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    qualify: bool,
    parameter_types: &[i32],
) -> Result<Schema, CassieError> {
    infer_source_schema_with_outer(
        source,
        catalog,
        cte_schemas,
        user_functions,
        qualify,
        parameter_types,
        None,
    )
}

pub(in crate::sql::binder) fn infer_source_schema_with_outer(
    source: &QuerySource,
    catalog: &Catalog,
    cte_schemas: &HashMap<String, Schema>,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    qualify: bool,
    parameter_types: &[i32],
    outer_fields: Option<&Schema>,
) -> Result<Schema, CassieError> {
    infer_source_schemas(
        source,
        catalog,
        cte_schemas,
        user_functions,
        qualify,
        parameter_types,
        outer_fields,
    )
    .map(|source| source.lookup)
}

fn infer_collection_schemas(
    catalog: &Catalog,
    cte_schemas: &HashMap<String, Schema>,
    name: &crate::sql::IdentifierPath,
    qualify: bool,
) -> Result<SourceSchemas, CassieError> {
    let output = collection_schema(catalog, cte_schemas, name)?;
    let qualifiers = crate::catalog::qualifier_variants(name);
    let carries_hidden_identity = catalog.get_schema(name).is_some()
        && catalog.get_view(name).is_none()
        && catalog.get_materialized_projection(name).is_none()
        && catalog
            .get_schema(name)
            .is_some_and(|schema| !schema.declares_id());
    let mut fields = Vec::with_capacity(output.fields.len() + usize::from(carries_hidden_identity));
    if carries_hidden_identity {
        fields.push(SourceField {
            visible: crate::types::row_identity::LEGACY_ID_COLUMN.to_owned(),
            physical: crate::types::row_identity::ROW_IDENTITY_COLUMN.to_owned(),
            hidden: true,
            qualifiers: qualifiers.clone(),
            data_type: DataType::Text,
            nullable: true,
        });
    }
    fields.extend(
        output
            .fields
            .into_iter()
            .map(|field| SourceField::from_field(field, qualifiers.clone())),
    );
    Ok(SourceSchemas::new(fields, qualify))
}

pub(super) fn infer_source_schemas(
    source: &QuerySource,
    catalog: &Catalog,
    cte_schemas: &HashMap<String, Schema>,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    qualify: bool,
    parameter_types: &[i32],
    outer_fields: Option<&Schema>,
) -> Result<SourceSchemas, CassieError> {
    let inferred = match source {
        QuerySource::Values { rows } => {
            let fields = super::super::values::schema(rows, user_functions, parameter_types)?
                .fields
                .into_iter()
                .map(|field| SourceField::from_field(field, Vec::new()))
                .collect();
            SourceSchemas::new(fields, false)
        }
        QuerySource::Aliased {
            source,
            alias,
            column_aliases,
        } => {
            let inner = infer_source_schemas(
                source,
                catalog,
                cte_schemas,
                user_functions,
                false,
                parameter_types,
                outer_fields,
            )?;
            let listed =
                super::super::column_list::written_list(source, column_aliases, &[], catalog);
            if listed.len() > inner.fields.len() {
                return Err(CassieError::Planner(
                    "relation alias list has more names than source columns".into(),
                ));
            }
            let qualifier = cassie_binder::aliases::qualifier(alias);
            let visible_qualifier = crate::sql::ColumnIdentifierPath::parse(alias)
                .map_or_else(|_| alias.to_owned(), |path| path.namespace_key());
            let fields = inner
                .fields
                .into_iter()
                .filter(|field| !field.hidden)
                .enumerate()
                .map(|(index, mut field)| {
                    if let Some(name) = listed.get(index) {
                        field.visible.clone_from(name);
                    }
                    field.qualifiers = vec![qualifier.clone(), visible_qualifier.clone()];
                    field
                })
                .collect();
            SourceSchemas::new(fields, true)
        }
        QuerySource::TableSample { source, .. } => infer_source_schemas(
            source,
            catalog,
            cte_schemas,
            user_functions,
            qualify,
            parameter_types,
            outer_fields,
        )?,
        QuerySource::Collection(name) => {
            infer_collection_schemas(catalog, cte_schemas, name, qualify)?
        }
        QuerySource::Cte(name) => {
            let output = cte_schemas
                .get(name)
                .cloned()
                .ok_or_else(|| CassieError::CollectionNotFound(name.clone()))?;
            let qualifier = crate::sql::cte_identity::qualifier(name);
            let fields = output
                .fields
                .into_iter()
                .map(|field| SourceField::from_field(field, vec![qualifier.clone(), name.clone()]))
                .collect();
            SourceSchemas::new(fields, true)
        }
        QuerySource::SingleRow => SourceSchemas::new(Vec::new(), false),
        QuerySource::TableFunction { name, .. } => {
            let qualifiers = vec![name.clone()];
            let fields = super::super::table_functions::typed_columns(
                source,
                outer_fields,
                user_functions,
                parameter_types,
            )?
            .into_iter()
            .map(|(name, data_type)| SourceField {
                visible: name.clone(),
                physical: crate::sql::ColumnIdentifierPath::stored_field_key(&name),
                hidden: false,
                qualifiers: qualifiers.clone(),
                data_type,
                nullable: true,
            })
            .collect();
            SourceSchemas::new(fields, true)
        }
        QuerySource::Subquery {
            alias,
            select,
            lateral,
        } => {
            let output = infer_select_schema_with_outer(
                select,
                catalog,
                cte_schemas,
                user_functions,
                parameter_types,
                if *lateral { outer_fields } else { None },
            )?;
            let fields = output
                .fields
                .into_iter()
                .map(|field| SourceField::from_field(field, vec![alias.clone()]))
                .collect();
            SourceSchemas::new(fields, true)
        }
        QuerySource::Join { left, right, .. } => infer_join_source_schemas(
            left,
            right,
            catalog,
            cte_schemas,
            user_functions,
            parameter_types,
            outer_fields,
        )?,
    };
    Ok(inferred)
}

fn infer_join_source_schemas(
    left: &QuerySource,
    right: &QuerySource,
    catalog: &Catalog,
    cte_schemas: &HashMap<String, Schema>,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
    outer_fields: Option<&Schema>,
) -> Result<SourceSchemas, CassieError> {
    let mut left_schema = infer_source_schemas(
        left,
        catalog,
        cte_schemas,
        user_functions,
        true,
        parameter_types,
        outer_fields,
    )?;
    let mut lateral_scope = left_schema.lookup.clone();
    append_source_qualifiers(left, catalog, cte_schemas, &mut lateral_scope)?;
    if let Some(outer) = outer_fields {
        lateral_scope.fields.extend(outer.fields.iter().cloned());
    }
    let right_schema = infer_source_schemas(
        right,
        catalog,
        cte_schemas,
        user_functions,
        true,
        parameter_types,
        Some(&lateral_scope),
    )?;
    left_schema.fields.extend(right_schema.fields);
    Ok(SourceSchemas::new(left_schema.fields, true))
}

fn collection_schema(
    catalog: &Catalog,
    cte_schemas: &HashMap<String, Schema>,
    name: &crate::sql::IdentifierPath,
) -> Result<Schema, CassieError> {
    if let Some(cte) =
        crate::sql::cte_identity::reference_name(name).and_then(|name| cte_schemas.get(name))
    {
        return Ok(cte.clone());
    }
    relation_output_schema(catalog, name)
}

pub(in crate::sql::binder) fn append_source_qualifiers(
    source: &crate::sql::ast::QuerySource,
    catalog: &Catalog,
    cte_schemas: &HashMap<String, Schema>,
    schema: &mut Schema,
) -> Result<(), CassieError> {
    match source {
        QuerySource::Collection(name) => {
            let qualified = infer_collection_schemas(catalog, cte_schemas, name, true)?.lookup;
            schema.fields.extend(qualified.fields);
        }
        QuerySource::Join { left, right, .. } => {
            append_source_qualifiers(left, catalog, cte_schemas, schema)?;
            append_source_qualifiers(right, catalog, cte_schemas, schema)?;
        }
        QuerySource::Aliased { .. } => {}
        _ => {}
    }
    Ok(())
}

fn lookup_schema(fields: &[SourceField], qualify: bool) -> Schema {
    let mut lookup = Vec::new();
    for field in fields {
        push_lookup(&mut lookup, field, &field.physical);
        if field.visible != field.physical || !field.hidden {
            push_lookup(&mut lookup, field, &field.visible);
        }
        if qualify {
            for qualifier in &field.qualifiers {
                push_lookup(
                    &mut lookup,
                    field,
                    &format!("{qualifier}.{}", field.physical),
                );
                if field.visible != field.physical {
                    push_lookup(
                        &mut lookup,
                        field,
                        &format!("{qualifier}.{}", field.visible),
                    );
                }
            }
        }
    }
    Schema { fields: lookup }
}

fn push_lookup(fields: &mut Vec<FieldSchema>, source: &SourceField, name: &str) {
    if fields.iter().any(|field| field.name == name) {
        return;
    }
    fields.push(FieldSchema {
        name: name.to_owned(),
        data_type: source.data_type.clone(),
        nullable: source.nullable,
    });
}

#[cfg(test)]
mod tests {
    use super::infer_source_schemas;
    use crate::catalog::Catalog;
    use crate::sql::ast::QuerySource;
    use crate::types::DataType;
    use std::collections::HashMap;

    #[test]
    fn should_keep_base_internal_identity_in_lookup_but_not_output() {
        // Arrange
        let catalog = Catalog::new();
        catalog.register_collection("items", vec![("name".into(), DataType::Text)]);
        let source = QuerySource::Collection(
            crate::sql::IdentifierPath::parse("items").expect("collection path"),
        );

        // Act
        let schemas = infer_source_schemas(
            &source,
            &catalog,
            &HashMap::new(),
            &HashMap::new(),
            true,
            &[],
            None,
        )
        .expect("source schema");

        // Assert
        assert_eq!(
            schemas
                .output
                .fields
                .iter()
                .map(|field| field.name.as_str())
                .collect::<Vec<_>>(),
            ["name"]
        );
        assert_eq!(
            schemas.fields[0].physical,
            crate::types::row_identity::ROW_IDENTITY_COLUMN
        );
        assert!(schemas.fields[0].hidden);
        assert!(schemas.lookup.fields.iter().any(|field| field.name == "id"));
        assert!(schemas
            .lookup
            .fields
            .iter()
            .any(|field| field.name == "_id"));
        assert!(schemas
            .lookup
            .fields
            .iter()
            .any(|field| field.name == "items.id"));
    }
}
