use crate::catalog::CatalogQueryIndexes;
use crate::catalog::{
    local_name, relation_belongs_to_database, relation_schema_name, schema_belongs_to_database,
    Catalog, FieldConstraint, IndexMeta,
};
use crate::types::{DataType, TypedValue, Value};
use cassie_core::types::ExtendedType;
use cassie_storage::adapter::Midge;

use super::VirtualRow;
use attributes::{attribute_row, AttributeSpec};
use column_numbers::ColumnNumbers;

use cassie_catalog::virtual_views::pg::{acl, attributes, type_identity};
pub(super) use cassie_catalog::virtual_views::pg::{
    collation, constraint_oid, database_oid, descriptions, index_oid, namespace_oid,
    postgres_role_oid, relation_namespace, relation_oid, row_sort_key, vector_catalogs,
    COLUMNAR_ACCESS_METHOD_OID,
};
pub(super) use cassie_catalog::virtual_views::row::{
    bool, bool_value, int, int_value, oid, string, text,
};
#[path = "virtual_views_pg/account_catalogs.rs"]
pub(super) mod account_catalogs;
#[path = "virtual_views_pg/column_numbers.rs"]
pub(super) mod column_numbers;
#[path = "virtual_views_pg/composite_catalogs.rs"]
mod composite_catalogs;
#[path = "virtual_views_pg/domain_catalogs.rs"]
mod domain_catalogs;
#[path = "virtual_views_pg/enum_catalogs.rs"]
pub(super) mod enum_catalogs;
#[path = "virtual_views_pg/index_attributes.rs"]
mod index_attributes;
#[path = "virtual_views_pg/index_definitions.rs"]
mod index_definitions;
pub(super) use index_definitions::{
    format_index_expression as format_expression, index_definition_by_name, index_definition_by_oid,
};
#[path = "virtual_views_pg/type_rows.rs"]
mod type_rows;
use type_rows::{builtin_type_rows, type_row_with_oid};

fn text_array(name: &str) -> (String, DataType) {
    (name.to_owned(), DataType::Array(Box::new(DataType::Text)))
}

pub(super) fn namespace_schema() -> Vec<(String, DataType)> {
    vec![
        oid("oid"),
        ("nspname".to_owned(), DataType::Name),
        oid("nspowner"),
        text_array("nspacl"),
    ]
}

pub(super) fn class_schema() -> Vec<(String, DataType)> {
    vec![
        oid("oid"),
        ("relname".to_owned(), DataType::Name),
        ("relkind".to_owned(), DataType::Char { length: Some(1) }),
        oid("relam"),
        oid("relnamespace"),
        int("relnamespace_oid"),
        oid("reltoastrelid"),
        oid("reltype"),
        oid("relowner"),
        bool("relhasindex"),
        text("relpersistence"),
        (
            "reltuples".to_owned(),
            DataType::Extended(ExtendedType::Real),
        ),
        text_array("relacl"),
        text("reloptions"),
        ("relchecks".to_owned(), DataType::SmallInt),
        bool("relhasrules"),
        bool("relhastriggers"),
        bool("relrowsecurity"),
        bool("relforcerowsecurity"),
        bool("relispartition"),
        oid("reltablespace"),
        oid("reloftype"),
        text("relreplident"),
        text("relpartbound"),
    ]
}

pub(super) fn access_method_schema() -> Vec<(String, DataType)> {
    vec![
        oid("oid"),
        ("amname".to_owned(), DataType::Name),
        ("amtype".to_owned(), DataType::Char { length: Some(1) }),
    ]
}

pub(super) fn attribute_schema() -> Vec<(String, DataType)> {
    vec![
        oid("attrelid"),
        int("attrelid_oid"),
        ("attname".to_owned(), DataType::Name),
        ("attnum".to_owned(), DataType::SmallInt),
        oid("atttypid"),
        bool("attnotnull"),
        int("atttypmod"),
        bool("atthasdef"),
        bool("attisdropped"),
        text("attidentity"),
        text("attgenerated"),
        text("attstorage"),
        text("attcompression"),
        oid("attcollation"),
        ("attstattarget".to_owned(), DataType::SmallInt),
        text_array("attacl"),
    ]
}

pub(super) fn indexes_schema() -> Vec<(String, DataType)> {
    vec![
        text("schemaname"),
        text("tablename"),
        text("indexname"),
        text("indexdef"),
    ]
}

pub(super) fn index_schema() -> Vec<(String, DataType)> {
    vec![
        oid("indexrelid"),
        oid("indrelid"),
        int("indexrelid_oid"),
        int("indrelid_oid"),
        bool("indisunique"),
        bool("indisprimary"),
        bool("indnullsnotdistinct"),
        text("indkey"),
        ("indnatts".to_owned(), DataType::SmallInt),
        ("indnkeyatts".to_owned(), DataType::SmallInt),
        text("indoption"),
        bool("indisvalid"),
        bool("indisready"),
        text("indpred"),
        text("indexprs"),
        bool("indisclustered"),
        bool("indisreplident"),
    ]
}

pub(super) fn attrdef_schema() -> Vec<(String, DataType)> {
    vec![
        oid("adrelid"),
        int("adrelid_oid"),
        ("adnum".to_owned(), DataType::SmallInt),
        text("adbin"),
        text("adsrc"),
    ]
}

pub(super) fn type_schema() -> Vec<(String, DataType)> {
    vec![
        oid("oid"),
        ("typname".to_owned(), DataType::Name),
        oid("typnamespace"),
        ("typlen".to_owned(), DataType::SmallInt),
        bool("typbyval"),
        text("typtype"),
        text("typcategory"),
        text("typdelim"),
        text("typalign"),
        oid("typelem"),
        oid("typarray"),
        oid("typbasetype"),
        bool("typnotnull"),
        int("typtypmod"),
        oid("typrelid"),
        oid("typcollation"),
        text("typdefault"),
        oid("typowner"),
        text_array("typacl"),
        oid("tableoid"),
    ]
}

pub(super) fn pg_namespace(catalog: &Catalog, current_database: Option<&str>) -> Vec<VirtualRow> {
    let mut rows = vec![
        namespace_row(
            catalog,
            "information_schema",
            "information_schema",
            current_database,
        ),
        namespace_row(catalog, "pg_catalog", "pg_catalog", current_database),
        namespace_row(catalog, "public", "public", current_database),
    ];
    rows.extend(
        catalog
            .list_namespaces()
            .into_iter()
            .filter(|namespace| {
                current_database
                    .is_none_or(|database| schema_belongs_to_database(&namespace.name, database))
            })
            .map(|namespace| {
                namespace_row(
                    catalog,
                    &namespace.name,
                    &local_name(&namespace.name),
                    current_database,
                )
            }),
    );
    rows.extend(
        temporary_schemas(catalog, current_database)
            .iter()
            .map(|schema| namespace_row(catalog, schema, &local_name(schema), current_database)),
    );
    rows.sort_by_key(row_sort_key);
    rows.dedup_by_key(|row| row_sort_key(row));
    rows
}

/// The schemas of temporary tables in `database` with their OIDs.
pub(crate) fn temporary_schema_oids(catalog: &Catalog, database: &str) -> Vec<(String, i64)> {
    temporary_schemas(catalog, Some(database))
        .into_iter()
        .map(|schema| {
            let oid = namespace_oid(catalog, &schema);
            (schema, oid)
        })
        .collect()
}

/// The schemas of temporary tables, which have no record of their own.
fn temporary_schemas(
    catalog: &Catalog,
    current_database: Option<&str>,
) -> std::collections::BTreeSet<String> {
    catalog
        .list_collections_canonical()
        .iter()
        .map(|table| relation_namespace(&table.name))
        .filter(|schema| {
            crate::catalog::is_temporary_schema(&local_name(schema))
                && current_database
                    .is_none_or(|database| schema_belongs_to_database(schema, database))
        })
        .collect()
}

pub(super) fn pg_class(catalog: &Catalog, current_database: Option<&str>) -> Vec<VirtualRow> {
    let mut rows = catalog
        .list_table_collections_canonical()
        .into_iter()
        .filter(|collection| {
            current_database
                .is_none_or(|database| relation_belongs_to_database(&collection.name, database))
                && catalog
                    .materialized_projection_for_output(&collection.name)
                    .is_none()
        })
        .map(|collection| class_row(catalog, &collection.name, "r", None, current_database))
        .collect::<Vec<_>>();
    rows.extend(
        catalog
            .list_views()
            .into_iter()
            .filter(|view| {
                current_database
                    .is_none_or(|database| relation_belongs_to_database(&view.name, database))
            })
            .map(|view| class_row(catalog, &view.name, "v", None, current_database)),
    );
    rows.extend(
        catalog
            .list_projection_metadata()
            .into_iter()
            .filter(|projection| {
                projection.kind == crate::catalog::ProjectionKind::Materialized
                    && projection
                        .materialized
                        .as_ref()
                        .is_some_and(crate::catalog::is_sql_materialized_view)
                    && current_database.is_none_or(|database| {
                        relation_belongs_to_database(&projection.collection, database)
                    })
            })
            .map(|projection| {
                class_row(catalog, &projection.collection, "m", None, current_database)
            }),
    );
    rows.extend(
        catalog
            .list_sequences()
            .into_iter()
            .filter(|sequence| {
                current_database
                    .is_none_or(|database| relation_belongs_to_database(&sequence.name, database))
            })
            .map(|sequence| class_row(catalog, &sequence.name, "S", None, current_database)),
    );
    rows.extend(
        sorted_indexes(catalog)
            .into_iter()
            .filter(|index| {
                catalog.is_published_in_postgresql_catalogs(index, current_database)
                    && current_database.is_none_or(|database| {
                        relation_belongs_to_database(&index.collection, database)
                    })
            })
            .map(|index| class_row(catalog, &index.name, "i", Some(&index), current_database)),
    );
    rows.extend(composite_catalogs::class_rows(catalog, current_database));
    rows.sort_by_key(row_sort_key);
    rows
}

#[cfg(test)]
std::thread_local! {
    static ATTRIBUTE_SCHEMA_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn pg_attribute(
    catalog: &Catalog,
    midge: &Midge,
    current_database: Option<&str>,
) -> Result<Vec<VirtualRow>, cassie_runtime::CassieError> {
    let mut rows = Vec::new();
    for collection in catalog.list_table_collections_canonical() {
        if current_database
            .is_some_and(|database| !relation_belongs_to_database(&collection.name, database))
        {
            continue;
        }
        #[cfg(test)]
        ATTRIBUTE_SCHEMA_READS.set(ATTRIBUTE_SCHEMA_READS.get() + 1);
        let columns = column_numbers::listed_columns(catalog, midge, &collection.name)?;
        let constraints = catalog.get_constraints(&collection.name);
        for field in &columns {
            let constraint = if field.retired {
                None
            } else {
                constraint_for_field(&constraints, &field.name)
            };
            let field_name = if field.retired {
                dropped_attribute_name(field.number)
            } else {
                field.name.clone()
            };
            let mut row = attribute_row(
                catalog,
                &collection.name,
                &AttributeSpec {
                    field_name: &field_name,
                    data_type: &field.data_type,
                    attnum: i64::from(field.number),
                    constraint,
                    is_dropped: field.retired,
                },
                current_database,
            );
            if let Some(domain) = field.data_type.domain().filter(|_| !field.retired) {
                domain_catalogs::mark_domain_column(&mut row, domain);
            }
            rows.push(row);
        }
    }
    for view in catalog.list_views() {
        if current_database
            .is_some_and(|database| !relation_belongs_to_database(&view.name, database))
        {
            continue;
        }
        for (index, field) in view.schema.fields.iter().enumerate() {
            rows.push(attribute_row(
                catalog,
                &view.name,
                &AttributeSpec {
                    field_name: &field.name,
                    data_type: &field.data_type,
                    attnum: i64::try_from(index + 1).unwrap_or(i64::MAX),
                    constraint: None,
                    is_dropped: false,
                },
                current_database,
            ));
        }
    }
    for projection in catalog.list_projection_metadata() {
        if projection.kind != crate::catalog::ProjectionKind::Materialized
            || current_database.is_some_and(|database| {
                !relation_belongs_to_database(&projection.collection, database)
            })
        {
            continue;
        }
        let Some(materialized) = projection
            .materialized
            .filter(crate::catalog::is_sql_materialized_view)
        else {
            continue;
        };
        for (index, field) in materialized.output_schema.fields.iter().enumerate() {
            rows.push(attribute_row(
                catalog,
                &projection.collection,
                &AttributeSpec {
                    field_name: &field.name,
                    data_type: &field.data_type,
                    attnum: i64::try_from(index + 1).unwrap_or(i64::MAX),
                    constraint: None,
                    is_dropped: false,
                },
                current_database,
            ));
        }
    }
    rows.extend(composite_catalogs::attribute_rows(
        catalog,
        current_database,
    ));
    rows.extend(index_attributes::rows(catalog, current_database));
    rows.sort_by_key(row_sort_key);
    Ok(rows)
}

pub(super) fn pg_indexes(catalog: &Catalog, current_database: Option<&str>) -> Vec<VirtualRow> {
    sorted_indexes(catalog)
        .into_iter()
        .filter(|index| {
            catalog.is_published_in_postgresql_catalogs(index, current_database)
                && current_database.is_none_or(|database| {
                    relation_belongs_to_database(&index.collection, database)
                })
        })
        .map(|index| {
            vec![
                string("schemaname", relation_schema_name(&index.collection)),
                string("tablename", local_name(&index.collection)),
                string("indexname", local_name(&index.name)),
                string("indexdef", index_definition(&index)),
            ]
        })
        .collect()
}

pub(super) fn pg_index(
    numbers: &ColumnNumbers<'_>,
    current_database: Option<&str>,
) -> Vec<VirtualRow> {
    let catalog = numbers.catalog();
    sorted_indexes(catalog)
        .into_iter()
        .filter(|index| {
            catalog.is_published_in_postgresql_catalogs(index, current_database)
                && current_database.is_none_or(|database| {
                    relation_belongs_to_database(&index.collection, database)
                })
        })
        .map(|index| {
            let primary = index_is_primary(catalog, &index);
            let ready = !index.is_outdated()
                && (!index.unique
                    || index.jsonb_key_version() == Some("1")
                    || !catalog.index_has_jsonb_keys(&index));
            vec![
                int_value("indexrelid", index_oid(&index)),
                int_value("indrelid", relation_oid(catalog, &index.collection)),
                int_value("indexrelid_oid", index_oid(&index)),
                int_value("indrelid_oid", relation_oid(catalog, &index.collection)),
                bool_value("indisunique", index.unique),
                bool_value("indisprimary", primary),
                bool_value("indnullsnotdistinct", index.nulls_not_distinct()),
                string("indkey", index_keys(numbers, &index)),
                int_value("indnatts", index_attribute_count(&index)),
                int_value("indnkeyatts", index_key_count(&index)),
                string("indoption", index_options(&index)),
                bool_value("indisvalid", ready),
                bool_value("indisready", ready),
                (
                    "indpred".into(),
                    index
                        .predicate
                        .as_ref()
                        .map_or(Value::Null, |predicate| Value::String(predicate.clone())),
                ),
                string(
                    "indexprs",
                    index
                        .normalized_expressions()
                        .iter()
                        .map(|expression| format_stored_expression(expression))
                        .collect::<Vec<_>>()
                        .join(", "),
                ),
                bool_value("indisclustered", false),
                bool_value("indisreplident", false),
            ]
        })
        .collect()
}

pub(super) fn pg_attrdef(
    numbers: &ColumnNumbers<'_>,
    current_database: Option<&str>,
) -> Vec<VirtualRow> {
    let catalog = numbers.catalog();
    let mut rows = Vec::new();
    for collection in catalog.list_collections_canonical() {
        if current_database
            .is_some_and(|database| !relation_belongs_to_database(&collection.name, database))
        {
            continue;
        }
        let Some(schema) = catalog.get_schema(&collection.name) else {
            continue;
        };
        let constraints = catalog.get_constraints(&collection.name);
        for field in &schema.fields {
            let Some(constraint) = constraint_for_field(&constraints, &field.name) else {
                continue;
            };
            let Some(default) = constraint_default_expression(constraint, &field.data_type) else {
                continue;
            };
            let Some(number) = numbers.find(&collection.name, |name| name == field.name) else {
                continue;
            };
            rows.push(vec![
                int_value("adrelid", relation_oid(catalog, &schema.collection)),
                int_value("adrelid_oid", relation_oid(catalog, &schema.collection)),
                int_value("adnum", number),
                string("adbin", default.clone()),
                string("adsrc", default),
            ]);
        }
    }
    rows.sort_by_key(row_sort_key);
    rows
}

pub(super) fn pg_type(catalog: &Catalog, current_database: Option<&str>) -> Vec<VirtualRow> {
    let mut rows = builtin_type_rows(catalog);
    let extensions = current_database.map_or_else(
        || catalog.list_extensions(),
        |database| catalog.list_extensions_for_database(database),
    );
    rows.extend(extensions.into_iter().filter_map(|extension| {
        if !extension.name.eq_ignore_ascii_case("vector") {
            return None;
        }
        let type_oid = extension
            .vector_type_object_id
            .and_then(crate::catalog::object_identity::normal_oid)?;
        Some(type_row_with_oid(
            catalog,
            &DataType::Vector(None),
            &extension.schema,
            i64::from(type_oid),
        ))
    }));
    rows.extend(composite_catalogs::type_rows(catalog, current_database));
    rows.extend(domain_catalogs::type_rows(catalog, current_database));
    rows.extend(enum_catalogs::type_rows(catalog, current_database));
    rows.sort_by_key(row_sort_key);
    rows
}

fn dropped_attribute_name(field_id: u32) -> String {
    format!("........pg.dropped.{field_id}........")
}

fn namespace_row(
    catalog: &Catalog,
    canonical: &str,
    name: &str,
    current_database: Option<&str>,
) -> VirtualRow {
    vec![
        int_value("oid", namespace_oid(catalog, canonical)),
        string("nspname", name),
        int_value("nspowner", postgres_role_oid()),
        (
            "nspacl".into(),
            acl::schema_acl(catalog, current_database, canonical),
        ),
    ]
}

fn class_row(
    catalog: &Catalog,
    name: &str,
    kind: &str,
    index: Option<&IndexMeta>,
    current_database: Option<&str>,
) -> VirtualRow {
    let relation_name = local_name(name);
    let namespace = index.map_or_else(
        || relation_namespace(name),
        |index| relation_namespace(&index.collection),
    );
    vec![
        int_value(
            "oid",
            index.map_or_else(|| relation_oid(catalog, name), index_oid),
        ),
        string("relname", relation_name),
        string("relkind", kind),
        int_value(
            "relam",
            relation_access_method_oid(catalog, current_database, (name, kind), index),
        ),
        int_value("relnamespace", namespace_oid(catalog, &namespace)),
        int_value("relnamespace_oid", namespace_oid(catalog, &namespace)),
        // Cassie does not create PostgreSQL TOAST relations.
        int_value("reltoastrelid", 0),
        // Tables own a derived row type; views, sequences and indexes do not.
        int_value(
            "reltype",
            composite_catalogs::relation_reltype(catalog, kind, name),
        ),
        int_value("relowner", postgres_role_oid()),
        bool_value("relhasindex", relation_has_indexes(catalog, name)),
        string(
            "relpersistence",
            if kind == "S" {
                catalog
                    .get_sequence(name)
                    .map_or("p", |sequence| sequence.persistence.code())
            } else if crate::catalog::is_temporary_schema(&local_name(&namespace)) {
                "t"
            } else {
                "p"
            },
        ),
        ("reltuples".into(), Value::Typed(TypedValue::Real(0.0))),
        (
            "relacl".into(),
            acl::table_acl(catalog, current_database, name, kind),
        ),
        index.and_then(index_reloptions).map_or_else(
            || ("reloptions".into(), Value::Null),
            |value| string("reloptions", value),
        ),
        int_value(
            "relchecks",
            if kind == "r" {
                catalog
                    .get_constraints(name)
                    .iter()
                    .filter(|constraint| constraint.check.is_some())
                    .count()
            } else {
                0
            },
        ),
        bool_value("relhasrules", false),
        bool_value("relhastriggers", false),
        bool_value("relrowsecurity", false),
        bool_value("relforcerowsecurity", false),
        bool_value("relispartition", false),
        int_value("reltablespace", 0),
        int_value("reloftype", 0),
        string("relreplident", if kind == "r" { "d" } else { "n" }),
        ("relpartbound".into(), Value::Null),
    ]
}

fn relation_access_method_oid(
    catalog: &Catalog,
    current_database: Option<&str>,
    (name, kind): (&str, &str),
    index: Option<&IndexMeta>,
) -> i64 {
    match kind {
        "r" if catalog.collection_storage_mode(name).is_some_and(
            crate::catalog::collections::CollectionStorageMode::uses_column_store_storage,
        ) =>
        {
            COLUMNAR_ACCESS_METHOD_OID
        }
        "r" | "m" => 2,
        "i" => index.map_or(0, |index| match index.access_method() {
            "btree" => 403,
            "hash" => 405,
            "gin" => 2742,
            "hnsw" | "ivfflat" => current_database
                .and_then(|database| catalog.get_extension(database, "vector"))
                .and_then(|extension| extension.vector_catalog_identities)
                .map(|identities| match index.access_method() {
                    "hnsw" => identities.hnsw.access_method,
                    "ivfflat" => identities.ivfflat.access_method,
                    _ => 0,
                })
                .and_then(crate::catalog::object_identity::normal_oid)
                .map_or(0, i64::from),
            _ => 0,
        }),
        _ => 0,
    }
}

fn index_reloptions(index: &IndexMeta) -> Option<String> {
    let names = match index.access_method() {
        "hnsw" => &["m", "ef_construction"][..],
        "ivfflat" => &["lists"][..],
        _ if index.kind == crate::catalog::IndexKind::FullText => {
            &["stemming", "synonyms", "analyzer_version"][..]
        }
        _ => &["deduplicate_items", "fillfactor"][..],
    };
    let options = names
        .iter()
        .filter_map(|name| {
            index
                .options
                .get(*name)
                .filter(|value| *name != "stemming" || value.as_str() != "none")
                .map(|value| format!("{name}={value}"))
        })
        .collect::<Vec<_>>();
    (!options.is_empty()).then(|| format!("{{{}}}", options.join(",")))
}

fn relation_has_indexes(catalog: &Catalog, name: &str) -> bool {
    catalog.has_relation_index_history(name)
}

pub(super) fn sorted_indexes(catalog: &Catalog) -> Vec<IndexMeta> {
    let mut indexes = catalog.logical_indexes_snapshot();
    indexes.sort_by_key(|index| {
        (
            index.collection.to_ascii_lowercase(),
            index.name.to_ascii_lowercase(),
        )
    });
    indexes
}

pub(super) fn index_definition(index: &IndexMeta) -> String {
    index_definitions::index_definition(index)
}

pub(crate) fn index_column_definition_by_oid(
    catalog: &Catalog,
    oid: i64,
    column: i64,
) -> Option<String> {
    index_definitions::index_column_definition_by_oid(catalog, oid, column)
}

pub(crate) fn index_column_definition_by_name(
    catalog: &Catalog,
    name: &str,
    column: i64,
) -> Option<String> {
    index_definitions::index_column_definition_by_name(catalog, name, column)
}

pub(super) fn format_stored_expression(raw: &str) -> String {
    index_definitions::format_stored_expression(raw)
}

pub(crate) use index_definitions::without_outer_parentheses;

fn index_is_primary(catalog: &Catalog, index: &IndexMeta) -> bool {
    let primary_fields = catalog
        .get_constraints(&index.collection)
        .into_iter()
        .filter(|constraint| constraint.primary_key)
        .collect::<Vec<_>>();
    if primary_fields.is_empty() {
        return false;
    }

    if primary_fields.iter().any(|constraint| {
        constraint
            .primary_key_name
            .as_deref()
            .is_some_and(|name| *name == *local_name(&index.name))
    }) {
        return true;
    }

    let mut ordered_primary_fields = primary_fields
        .into_iter()
        .map(|constraint| {
            (
                constraint.primary_key_ordinal.unwrap_or(u32::MAX),
                constraint.field,
            )
        })
        .collect::<Vec<_>>();
    ordered_primary_fields.sort_by_key(|(ordinal, field)| (*ordinal, field.to_ascii_lowercase()));
    let ordered_primary_fields = ordered_primary_fields
        .into_iter()
        .map(|(_, field)| field)
        .collect::<Vec<_>>();
    let index_fields = index.normalized_fields();

    ordered_primary_fields.len() == index_fields.len()
        && ordered_primary_fields
            .iter()
            .zip(index_fields.iter())
            .all(|(left, right)| left.eq_ignore_ascii_case(right))
}

fn index_keys(numbers: &ColumnNumbers<'_>, index: &IndexMeta) -> String {
    let number = |field: String| {
        numbers
            .find(&index.collection, |candidate| {
                crate::sql::ColumnIdentifierPath::same_stored_field(candidate, &field)
            })
            .unwrap_or(0)
            .to_string()
    };
    index
        .normalized_fields()
        .into_iter()
        .map(number)
        .chain(
            index
                .normalized_expressions()
                .into_iter()
                .map(|_| "0".to_string()),
        )
        .chain(index.normalized_include_fields().into_iter().map(number))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn index_key_count(index: &IndexMeta) -> usize {
    index.normalized_fields().len() + index.normalized_expressions().len()
}

pub(super) fn index_attribute_count(index: &IndexMeta) -> usize {
    index_key_count(index) + index.normalized_include_fields().len()
}

fn index_options(index: &IndexMeta) -> String {
    (0..index.normalized_fields().len() + index.normalized_expressions().len())
        .map(|position| {
            let descending = index
                .key_option(position, "order")
                .is_some_and(|order| order.eq_ignore_ascii_case("desc"));
            let nulls_first = index
                .key_option(position, "nulls")
                .map_or(descending, |nulls| nulls.eq_ignore_ascii_case("first"));
            u8::from(descending) | (u8::from(nulls_first) << 1)
        })
        .map(|option| option.to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

fn constraint_for_field<'a>(
    constraints: &'a [FieldConstraint],
    field: &str,
) -> Option<&'a FieldConstraint> {
    constraints.iter().find(|constraint| {
        crate::sql::ColumnIdentifierPath::same_stored_field(&constraint.field, field)
    })
}

pub(super) fn constraint_default_expression(
    constraint: &FieldConstraint,
    data_type: &crate::types::DataType,
) -> Option<String> {
    if let Some(rule) = &constraint.generated {
        return format_expression(rule.bound_expression.as_deref()?);
    }
    if let Some(sequence) = constraint.default_sequence.as_deref() {
        return Some(crate::catalog::canonical_nextval_expression(sequence));
    }
    if let Some(expression) = constraint.default_expression.as_ref() {
        return Some(expression.clone());
    }
    constraint
        .default_value
        .as_ref()
        .map(|value| default_expression(value, data_type))
}

fn default_expression(value: &serde_json::Value, data_type: &crate::types::DataType) -> String {
    if value.is_null() {
        return "NULL".to_string();
    }
    if let Some(rendered) = crate::catalog::enum_types::default_expression(value, data_type) {
        return rendered;
    }
    if let Some(value) = value.as_str() {
        if matches!(
            data_type,
            crate::types::DataType::Extended(crate::types::extended::ExtendedType::Numeric(_))
        ) {
            return value.to_owned();
        }
        return format!("'{}'", value.replace('\'', "''"));
    }
    value.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Cassie;
    use crate::catalog::IndexKind;
    use crate::config::CassieRuntimeConfig;

    /// Refs #2064.
    #[test]
    fn should_read_only_the_requested_attribute_schema_among_one_hundred_tables() {
        // Arrange
        let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("root", None);
        let run = |sql: &str| cassie.execute_sql(&session, sql, vec![]).unwrap();
        for id in 0..99 {
            run(&format!("CREATE TABLE other_{id} (id INT)"));
        }
        run("CREATE TABLE t (id INT, label TEXT)");
        run("CREATE INDEX other_label ON other_0 (id)");
        ATTRIBUTE_SCHEMA_READS.set(0);

        // Act
        let direct = run("SELECT attname FROM pg_attribute WHERE attrelid = 'public.t'::regclass ORDER BY attnum");
        let reads = ATTRIBUTE_SCHEMA_READS.get();
        let join = run("SELECT a.attname FROM pg_class c JOIN pg_attribute a ON a.attrelid = c.oid WHERE c.relname = 't' ORDER BY a.attnum");

        // Assert
        assert_eq!(
            direct.rows(),
            &[vec![Value::from("id")], vec![Value::from("label")]]
        );
        assert_eq!(join.rows(), direct.rows());
        assert_eq!(reads, 1);
    }

    /// Refs #2064.
    #[test]
    fn should_keep_index_attributes_and_disjunctions_on_catalog_reads() {
        // Arrange
        let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("root", None);
        let run = |sql: &str| cassie.execute_sql(&session, sql, vec![]).unwrap();
        run("CREATE TABLE t (id INT, label TEXT)");
        run("CREATE INDEX by_label ON t (label)");
        run("CREATE TABLE u (other INT)");

        // Act
        let index =
            run("SELECT a.attname FROM pg_attribute AS a WHERE 'by_label'::regclass = a.attrelid");
        let both = run("SELECT attname FROM pg_attribute WHERE attrelid = 't'::regclass OR attrelid = 'u'::regclass ORDER BY attname");
        let error = cassie.execute_sql(
            &session,
            "SELECT attname FROM pg_attribute WHERE 1 / 0 = 1 AND attrelid = 't'::regclass",
            vec![],
        );

        // Assert
        assert_eq!(index.rows(), &[vec![Value::from("label")]]);
        assert_eq!(
            both.rows(),
            &[
                vec![Value::from("id")],
                vec![Value::from("label")],
                vec![Value::from("other")]
            ]
        );
        assert!(error.is_err());
    }

    #[test]
    fn should_leave_unselected_native_index_methods_without_catalog_oids() {
        // Arrange
        let catalog = Catalog::new();
        let indexes =
            [IndexKind::Vector, IndexKind::Column, IndexKind::TimeSeries].map(|kind| IndexMeta {
                definition_semantics_version: 0,
                collection: "items".to_string(),
                name: "items_idx".to_string(),
                field: "value".to_string(),
                fields: vec!["value".to_string()],
                expressions: Vec::new(),
                include_fields: Vec::new(),
                predicate: None,
                kind,
                unique: false,
                options: std::collections::BTreeMap::new(),
            });

        // Act
        let access_method_oids = indexes
            .iter()
            .map(|index| relation_access_method_oid(&catalog, None, ("", "i"), Some(index)))
            .collect::<Vec<_>>();

        // Assert
        assert_eq!(access_method_oids, vec![0, 0, 0]);
    }
}
