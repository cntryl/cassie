//! The authoritative SQL shape of every relation source.
//!
//! A source column has one visible SQL name, one physical row key and one set
//! of relation qualifiers. Output schemas and expression-lookup schemas are
//! projections of that shape; they must not independently invent identities or
//! column spellings.
use super::relation_output_schema;
use super::{Catalog, DataType, FieldSchema, HashMap, QuerySource, Schema};
use cassie_runtime::CassieError;

pub(in crate::sql::binder) const HIDDEN_SOURCE_IDENTITY: &str = "\0cassie_hidden_source_identity";

#[derive(Clone, Debug)]
pub(in crate::sql::binder) struct SourceField {
    pub(in crate::sql::binder) visible: String,
    pub(in crate::sql::binder) physical: String,
    pub(in crate::sql::binder) hidden: bool,
    pub(in crate::sql::binder) lookup_visible: bool,
    pub(in crate::sql::binder) qualifiers: Vec<String>,
    pub(in crate::sql::binder) data_type: DataType,
    pub(in crate::sql::binder) nullable: bool,
}

impl SourceField {
    pub(in crate::sql::binder) fn from_field(field: FieldSchema, qualifiers: Vec<String>) -> Self {
        if field.name == HIDDEN_SOURCE_IDENTITY {
            return Self {
                visible: crate::types::row_identity::LEGACY_ID_COLUMN.to_owned(),
                physical: crate::types::row_identity::ROW_IDENTITY_COLUMN.to_owned(),
                hidden: true,
                lookup_visible: false,
                qualifiers,
                data_type: field.data_type,
                nullable: field.nullable,
            };
        }
        let physical = crate::sql::ColumnIdentifierPath::stored_field_key(&field.name);
        Self {
            visible: field.name,
            physical,
            hidden: false,
            lookup_visible: true,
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

pub(in crate::sql::binder) struct SourceSchemas {
    pub(in crate::sql::binder) fields: Vec<SourceField>,
    pub(in crate::sql::binder) output: Schema,
    pub(in crate::sql::binder) lookup: Schema,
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
            lookup_visible: true,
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

pub(in crate::sql::binder) fn infer_source_schemas(
    source: &QuerySource,
    catalog: &Catalog,
    cte_schemas: &HashMap<String, Schema>,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    qualify: bool,
    parameter_types: &[i32],
    outer_fields: Option<&Schema>,
) -> Result<SourceSchemas, CassieError> {
    infer_source_schemas_with_ctes(
        source,
        catalog,
        cte_schemas,
        None,
        user_functions,
        qualify,
        parameter_types,
        outer_fields,
    )
}

fn infer_source_schemas_with_ctes(
    source: &QuerySource,
    catalog: &Catalog,
    cte_schemas: &HashMap<String, Schema>,
    cte_fields: Option<&HashMap<String, Vec<SourceField>>>,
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
            let inner = infer_source_schemas_with_ctes(
                source,
                catalog,
                cte_schemas,
                cte_fields,
                user_functions,
                false,
                parameter_types,
                outer_fields,
            )?;
            let listed =
                super::super::column_list::written_list(source, column_aliases, &[], catalog);
            let visible_width = inner.fields.iter().filter(|field| !field.hidden).count();
            if listed.len() > visible_width {
                return Err(CassieError::Planner(
                    "relation alias list has more names than source columns".into(),
                ));
            }
            let qualifier = cassie_binder::aliases::qualifier(alias);
            let visible_qualifier = crate::sql::ColumnIdentifierPath::parse(alias)
                .map_or_else(|_| alias.to_owned(), |path| path.namespace_key());
            let mut visible_index = 0;
            let names_id = listed.iter().any(|name| name == "id");
            let fields = inner
                .fields
                .into_iter()
                .map(|mut field| {
                    if field.hidden && names_id && field.lookup_visible {
                        // The column list names a declared field `id`. Keep
                        // the physical key reachable only through `_id`.
                        field.visible.clone_from(&field.physical);
                    } else if !field.hidden {
                        if let Some(name) = listed.get(visible_index) {
                            field.visible = super::super::commands::stored_spelling(name);
                        }
                        visible_index += 1;
                    }
                    field.qualifiers = vec![qualifier.clone(), visible_qualifier.clone()];
                    field
                })
                .collect();
            SourceSchemas::new(fields, true)
        }
        QuerySource::TableSample { source, .. } => infer_source_schemas_with_ctes(
            source,
            catalog,
            cte_schemas,
            cte_fields,
            user_functions,
            qualify,
            parameter_types,
            outer_fields,
        )?,
        QuerySource::Collection(name)
            if crate::sql::cte_identity::reference_name(name)
                .and_then(|name| cte_fields.and_then(|fields| fields.get(name)))
                .is_some() =>
        {
            let local = crate::sql::cte_identity::reference_name(name)
                .expect("CTE collection branch has a local name");
            let mut fields = cte_fields.expect("CTE collection branch has fields")[local].clone();
            for field in &mut fields {
                field.qualifiers = crate::catalog::qualifier_variants(name);
            }
            SourceSchemas::new(fields, qualify)
        }
        QuerySource::Collection(name) => {
            infer_collection_schemas(catalog, cte_schemas, name, qualify)?
        }
        QuerySource::Cte(name) => {
            if let Some(fields) = cte_fields.and_then(|fields| fields.get(name)) {
                let qualifier = crate::sql::cte_identity::qualifier(name);
                return Ok(SourceSchemas::new(
                    fields
                        .iter()
                        .cloned()
                        .map(|mut field| {
                            field.qualifiers = vec![qualifier.clone(), name.clone()];
                            field
                        })
                        .collect(),
                    qualify,
                ));
            }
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
                lookup_visible: true,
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
            let fields = infer_select_source_fields(
                select,
                catalog,
                cte_schemas,
                user_functions,
                parameter_types,
                if *lateral { outer_fields } else { None },
            )?;
            let fields = fields
                .into_iter()
                .map(|mut field| {
                    field.qualifiers = vec![alias.clone()];
                    field
                })
                .collect();
            SourceSchemas::new(fields, true)
        }
        QuerySource::Join { left, right, .. } => infer_join_source_schemas(
            left,
            right,
            catalog,
            cte_schemas,
            cte_fields,
            user_functions,
            parameter_types,
            outer_fields,
        )?,
    };
    Ok(inferred)
}

pub(in crate::sql::binder) fn infer_select_source_fields(
    select: &super::SelectStatement,
    catalog: &Catalog,
    outer_ctes: &HashMap<String, Schema>,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
    outer_fields: Option<&Schema>,
) -> Result<Vec<SourceField>, CassieError> {
    let mut cte_schemas = outer_ctes.clone();
    let mut cte_fields = HashMap::new();
    for cte in &select.ctes {
        let query = match &cte.query {
            super::CteQuery::Simple(statement) => statement,
            super::CteQuery::Recursive { base, .. } => base,
        };
        if let Some(body) = super::super::cte_bodies::select_view(query) {
            let mut fields = infer_select_source_fields(
                body.as_ref(),
                catalog,
                &cte_schemas,
                user_functions,
                parameter_types,
                outer_fields,
            )?;
            if !cte.aliases.is_empty() && !cte.aliases.iter().any(|alias| alias == "*") {
                let mut visible = 0;
                for field in &mut fields {
                    if field.hidden {
                        continue;
                    }
                    if let Some(alias) = cte.aliases.get(visible) {
                        field.visible.clone_from(alias);
                    }
                    visible += 1;
                }
            }
            cte_fields.insert(cte.name.clone(), fields);
        }
        let schema = super::infer_cte_schema_with_parameters(
            cte,
            catalog,
            &cte_schemas,
            user_functions,
            parameter_types,
        )?;
        cte_schemas.insert(cte.name.clone(), schema);
    }
    let source = infer_source_schemas_with_ctes(
        &select.source,
        catalog,
        &cte_schemas,
        Some(&cte_fields),
        user_functions,
        false,
        parameter_types,
        outer_fields,
    )?;
    let mut lookup = source.lookup.clone();
    append_source_qualifiers(&select.source, catalog, &cte_schemas, &mut lookup)?;
    if let Some(outer) = outer_fields {
        lookup.fields.extend(outer.fields.iter().cloned());
    }
    let mut fields = Vec::new();
    for item in &select.projection {
        if matches!(item, super::SelectItem::Wildcard) {
            fields.extend(source.fields.iter().cloned().map(|mut field| {
                if field.hidden {
                    field.lookup_visible = false;
                }
                field
            }));
            continue;
        }
        if let super::SelectItem::Column { name, .. } = item {
            if crate::sql::ColumnIdentifierPath::is_qualified_wildcard(name) {
                let Ok(path) = crate::sql::ColumnIdentifierPath::parse(name) else {
                    continue;
                };
                let qualifier = path.namespace_qualifier().unwrap_or_default();
                fields.extend(
                    source
                        .fields
                        .iter()
                        .filter(|field| {
                            field
                                .qualifiers
                                .iter()
                                .any(|candidate| candidate == &qualifier)
                        })
                        .cloned()
                        .map(|mut field| {
                            if field.hidden {
                                field.lookup_visible = false;
                            }
                            field
                        }),
                );
                continue;
            }
        }
        let schema = super::infer_projection_schema_with_parameters(
            std::slice::from_ref(item),
            &lookup,
            user_functions,
            parameter_types,
        );
        fields.extend(
            schema
                .fields
                .into_iter()
                .map(|field| SourceField::from_field(field, Vec::new())),
        );
    }
    if let Some(set) = &select.set {
        let right = infer_select_source_fields(
            &set.right,
            catalog,
            &cte_schemas,
            user_functions,
            parameter_types,
            outer_fields,
        )?;
        fields = merge_set_source_fields(fields, &right);
    }
    Ok(fields)
}

fn merge_set_source_fields(left: Vec<SourceField>, right: &[SourceField]) -> Vec<SourceField> {
    let visible = right.iter().filter(|field| !field.hidden);
    let hidden = right.iter().filter(|field| field.hidden);
    let (mut visible, mut hidden) = (visible, hidden);
    left.into_iter()
        .filter_map(|mut left| {
            let matching = if left.hidden {
                hidden.next()
            } else {
                visible.next()
            };
            let Some(right) = matching else {
                return (!left.hidden).then_some(left);
            };
            if let Some(data_type) = super::resolved_set_type(&left.data_type, &right.data_type) {
                left.data_type = data_type;
            }
            Some(left)
        })
        .collect()
}

fn infer_join_source_schemas(
    left: &QuerySource,
    right: &QuerySource,
    catalog: &Catalog,
    cte_schemas: &HashMap<String, Schema>,
    cte_fields: Option<&HashMap<String, Vec<SourceField>>>,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
    outer_fields: Option<&Schema>,
) -> Result<SourceSchemas, CassieError> {
    let mut left_schema = infer_source_schemas_with_ctes(
        left,
        catalog,
        cte_schemas,
        cte_fields,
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
    let right_schema = infer_source_schemas_with_ctes(
        right,
        catalog,
        cte_schemas,
        cte_fields,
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
        _ => {}
    }
    Ok(())
}

fn lookup_schema(fields: &[SourceField], qualify: bool) -> Schema {
    let mut lookup = Vec::new();
    for field in fields {
        if field.hidden && !field.lookup_visible {
            continue;
        }
        let visible = crate::sql::ColumnIdentifierPath::stored_field_key(&field.visible);
        push_lookup(&mut lookup, field, &field.physical);
        push_lookup(&mut lookup, field, &visible);
        push_lookup(&mut lookup, field, &field.visible);
        if qualify {
            for qualifier in &field.qualifiers {
                push_lookup(
                    &mut lookup,
                    field,
                    &format!("{qualifier}.{}", field.physical),
                );
                push_lookup(&mut lookup, field, &format!("{qualifier}.{visible}"));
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
    use super::{infer_select_source_fields, infer_source_schemas};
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

    #[test]
    fn should_preserve_hidden_provenance_through_alias_and_derived_star() {
        // Arrange
        let catalog = Catalog::new();
        catalog.register_collection("items", vec![("name".into(), DataType::Text)]);
        let parsed = crate::sql::parse_statement("SELECT * FROM (SELECT * FROM items) AS source")
            .expect("derived select");
        let crate::sql::ast::QueryStatement::Select(select) = parsed.statement else {
            panic!("expected SELECT");
        };

        // Act
        let fields = infer_select_source_fields(
            &select,
            &catalog,
            &HashMap::new(),
            &HashMap::new(),
            &[],
            None,
        )
        .expect("derived source fields");

        // Assert
        assert_eq!(fields.len(), 2);
        assert!(fields[0].hidden);
        assert!(!fields[0].lookup_visible);
        assert_eq!(fields[1].visible, "name");
        assert!(!fields[1].hidden);
    }

    #[test]
    fn should_preserve_hidden_provenance_through_a_cte_star() {
        // Arrange
        let catalog = Catalog::new();
        catalog.register_collection("items", vec![("name".into(), DataType::Text)]);
        let parsed = crate::sql::parse_statement(
            "WITH source AS (SELECT * FROM items) SELECT * FROM source",
        )
        .expect("CTE select");
        let crate::sql::ast::QueryStatement::Select(select) = parsed.statement else {
            panic!("expected SELECT");
        };

        // Act
        let fields = infer_select_source_fields(
            &select,
            &catalog,
            &HashMap::new(),
            &HashMap::new(),
            &[],
            None,
        )
        .expect("CTE source fields");

        // Assert
        assert_eq!(fields.len(), 2);
        assert!(fields[0].hidden);
        assert!(!fields[0].lookup_visible);
        assert_eq!(fields[1].visible, "name");
    }

    #[test]
    fn should_pair_union_visible_fields_and_preserve_matching_identity_only() {
        // Arrange
        let catalog = Catalog::new();
        catalog.register_collection("items", vec![("value".into(), DataType::Int)]);
        catalog.register_collection("wide_items", vec![("value".into(), DataType::BigInt)]);
        let query = |sql: &str| {
            let parsed = crate::sql::parse_statement(sql).expect("UNION select");
            let crate::sql::ast::QueryStatement::Select(select) = parsed.statement else {
                panic!("expected SELECT");
            };
            infer_select_source_fields(
                &select,
                &catalog,
                &HashMap::new(),
                &HashMap::new(),
                &[],
                None,
            )
            .expect("UNION source fields")
        };

        // Act
        let preserved = query("SELECT * FROM items UNION SELECT * FROM wide_items");
        let visible_only = query("SELECT * FROM items UNION SELECT value FROM items");

        // Assert
        assert_eq!(preserved.len(), 2);
        assert!(preserved[0].hidden);
        assert_eq!(preserved[0].data_type, DataType::Text);
        assert_eq!(preserved[1].visible, "value");
        assert_eq!(preserved[1].data_type, DataType::BigInt);
        assert_eq!(visible_only.len(), 1);
        assert!(!visible_only[0].hidden);
        assert_eq!(visible_only[0].visible, "value");
        assert_eq!(visible_only[0].data_type, DataType::Int);
    }
}
