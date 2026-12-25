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
            qualifiers,
            data_type: field.data_type,
            nullable: field.nullable,
        }
    }

    fn output(&self) -> FieldSchema {
        FieldSchema {
            name: self.visible.clone(),
            data_type: self.data_type.clone(),
            nullable: self.nullable,
        }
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
            fields: fields.iter().map(SourceField::output).collect(),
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
    let fields = output
        .fields
        .into_iter()
        .map(|field| SourceField::from_field(field, qualifiers.clone()))
        .collect();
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
    let output = relation_output_schema(catalog, name)?;
    Ok(visible_relation_schema(catalog, name.as_str(), output))
}

fn visible_relation_schema(catalog: &Catalog, name: &str, mut output: Schema) -> Schema {
    let base_without_declared_id = crate::catalog::virtual_views::schema(name).is_none()
        && catalog.get_view(name).is_none()
        && catalog.get_materialized_projection(name).is_none()
        && catalog
            .get_schema(name)
            .is_some_and(|schema| !schema.declares_id());
    if base_without_declared_id {
        output.fields.retain(|field| {
            !crate::types::row_identity::is_legacy_id_column(&field.name)
                || catalog.get_schema(name).is_some_and(|schema| {
                    schema
                        .fields
                        .iter()
                        .any(|declared| declared.name == field.name)
                })
        });
    }
    output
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
        QuerySource::Aliased { .. } => {}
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

fn lookup_schema(fields: &[SourceField], qualify: bool) -> Schema {
    let mut lookup = Vec::new();
    for field in fields {
        push_lookup(&mut lookup, field, &field.physical);
        if field.visible != field.physical {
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
