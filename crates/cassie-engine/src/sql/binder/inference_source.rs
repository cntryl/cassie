//! Keep the fields exported by a source distinct from name lookup aliases.
use super::{infer_select_schema_with_outer, relation_output_schema};
use super::{Catalog, DataType, FieldSchema, HashMap, QuerySource, Schema};
use cassie_runtime::CassieError;

pub(super) struct SourceSchemas {
    pub(super) output: Schema,
    pub(super) lookup: Schema,
}

impl SourceSchemas {
    fn new(output: Schema, qualifier: Option<&str>) -> Self {
        let lookup = qualifier.map_or_else(|| output.clone(), |name| qualify_schema(&output, name));
        Self { output, lookup }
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
    let mut schemas = SourceSchemas::new(output, None);
    if qualify {
        append_collection_qualifiers(&schemas.output, name, &mut schemas.lookup);
    }
    Ok(schemas)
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
        QuerySource::Values { rows } => SourceSchemas::new(
            super::super::values::schema(rows, user_functions, parameter_types)?,
            None,
        ),
        QuerySource::Aliased {
            source,
            alias,
            column_aliases,
        } => {
            let SourceSchemas {
                mut output,
                mut lookup,
            } = infer_source_schemas(
                source,
                catalog,
                cte_schemas,
                user_functions,
                false,
                parameter_types,
                outer_fields,
            )?;
            preserve_alias_identity(source, catalog, &mut lookup);
            let lookup = qualify_schema(&lookup, &cassie_binder::aliases::qualifier(alias));
            let listed =
                super::super::column_list::written_list(source, column_aliases, &[], catalog);
            for (field, alias) in output.fields.iter_mut().zip(&listed) {
                field.name.clone_from(alias);
            }
            SourceSchemas { output, lookup }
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
            let qualifier = qualify.then(|| crate::sql::cte_identity::qualifier(name));
            SourceSchemas::new(output, qualifier.as_deref())
        }
        QuerySource::SingleRow => SourceSchemas::new(Schema { fields: Vec::new() }, None),
        QuerySource::TableFunction { name, .. } => {
            let output = Schema {
                fields: super::super::table_functions::typed_columns(
                    source,
                    outer_fields,
                    user_functions,
                    parameter_types,
                )?
                .into_iter()
                .map(|(name, data_type)| FieldSchema {
                    name,
                    data_type,
                    nullable: true,
                })
                .collect(),
            };
            SourceSchemas::new(output, qualify.then_some(name.as_str()))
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
            SourceSchemas::new(output, Some(alias))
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
    left_schema.output.fields.extend(right_schema.output.fields);
    left_schema.lookup.fields.extend(right_schema.lookup.fields);
    Ok(left_schema)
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
            let fields = collection_schema(catalog, cte_schemas, name)?;
            append_collection_qualifiers(&fields, name, schema);
        }
        QuerySource::Join { left, right, .. } => {
            append_source_qualifiers(left, catalog, cte_schemas, schema)?;
            append_source_qualifiers(right, catalog, cte_schemas, schema)?;
        }
        QuerySource::Aliased { .. } => super::aliases::append_visible_fields(source, schema),
        _ => {}
    }
    Ok(())
}

fn append_collection_qualifiers(
    source: &Schema,
    name: &crate::sql::IdentifierPath,
    lookup: &mut Schema,
) {
    let qualifiers = crate::catalog::qualifier_variants(name);
    for field in &source.fields {
        let key = crate::sql::ColumnIdentifierPath::from_field_name(&field.name).lookup_key();
        for qualifier in &qualifiers {
            lookup.fields.push(FieldSchema {
                name: format!("{qualifier}.{key}"),
                data_type: field.data_type.clone(),
                nullable: field.nullable,
            });
        }
    }
}

fn qualify_schema(schema: &Schema, qualifier: &str) -> Schema {
    let qualifier = qualifier.to_ascii_lowercase();
    let mut fields = Vec::with_capacity(schema.fields.len() * 2);
    for field in &schema.fields {
        let key = crate::sql::ColumnIdentifierPath::from_field_name(&field.name).lookup_key();
        fields.push(field.clone());
        fields.push(FieldSchema {
            name: format!("{qualifier}.{key}"),
            data_type: field.data_type.clone(),
            nullable: field.nullable,
        });
    }
    Schema { fields }
}

fn preserve_alias_identity(source: &QuerySource, catalog: &Catalog, schema: &mut Schema) {
    if let QuerySource::Collection(name) = source {
        if catalog
            .get_schema(name)
            .is_some_and(|schema| !schema.declares_id())
        {
            if let Some(first) = schema.fields.first_mut() {
                first.name = "_id".into();
            }
        } else {
            schema.fields.push(FieldSchema {
                name: "_id".into(),
                data_type: DataType::Text,
                nullable: true,
            });
        }
    }
}
