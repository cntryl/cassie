//! The columns of indexes as `pg_attribute` lists them.
use std::collections::{HashMap, HashSet};

use super::super::virtual_views_completion::declared_type;
use super::domain_catalogs::replace;
use super::{attribute_row, index_oid, int_value, AttributeSpec, VirtualRow};
use crate::catalog::{relation_belongs_to_database, Catalog, IndexMeta};
use crate::sql::ast::Expr;
use crate::types::{DataType, FieldSchema, Schema};
use cassie_catalog::CollectionSchema;

pub(super) fn rows(
    catalog: &Catalog,
    current_database: Option<&str>,
    attribute_oid: Option<i64>,
) -> Vec<VirtualRow> {
    let mut rows = Vec::new();
    for index in super::sorted_indexes(catalog) {
        let oid = index_oid(&index);
        if attribute_oid.is_some_and(|requested| oid != requested) {
            continue;
        }
        let is_listed = catalog.is_published_in_postgresql_catalogs(&index, current_database)
            && current_database
                .is_none_or(|database| relation_belongs_to_database(&index.collection, database));
        #[cfg(test)]
        super::ATTRIBUTE_SCHEMA_READS.set(super::ATTRIBUTE_SCHEMA_READS.get() + 1);
        let Some(schema) = catalog.get_schema(&index.collection).filter(|_| is_listed) else {
            continue;
        };
        for (position, (name, data_type)) in columns(&index, &schema).into_iter().enumerate() {
            let spec = AttributeSpec {
                field_name: &name,
                data_type: &data_type,
                attnum: i64::try_from(position + 1).unwrap_or(i64::MAX),
                constraint: None,
                is_dropped: false,
            };
            let mut row = attribute_row(catalog, &index.name, &spec, current_database);
            for column in ["attrelid", "attrelid_oid"] {
                replace(&mut row, column, int_value(column, oid));
            }
            rows.push(row);
        }
    }
    rows
}

/// The key columns, the key expressions and the included columns. A name that is
/// taken gets a number, as in PostgreSQL.
fn columns(index: &IndexMeta, schema: &CollectionSchema) -> Vec<(String, DataType)> {
    let field = |name: String| {
        let data_type = declared_type(schema, &name).unwrap_or(DataType::Text);
        (name, data_type)
    };
    let expression = |text: &String| {
        serde_json::from_str::<Expr>(text).map_or_else(
            |_| ("expr".to_owned(), DataType::Text),
            |expression| {
                (
                    name_of(&expression),
                    type_of(&expression, schema).unwrap_or(DataType::Text),
                )
            },
        )
    };
    let mut taken = HashSet::new();
    index
        .normalized_fields()
        .into_iter()
        .map(field)
        .chain(index.normalized_expressions().iter().map(expression))
        .chain(index.normalized_include_fields().into_iter().map(field))
        .map(|(name, data_type)| {
            let mut unique = name.clone();
            let mut number = 0_usize;
            while !taken.insert(unique.clone()) {
                number += 1;
                unique = format!("{name}{number}");
            }
            (unique, data_type)
        })
        .collect()
}

fn name_of(expression: &Expr) -> String {
    match expression {
        Expr::Function(function) => crate::catalog::local_name(&function.name).to_ascii_lowercase(),
        _ => "expr".to_owned(),
    }
}

fn type_of(expression: &Expr, schema: &CollectionSchema) -> Option<DataType> {
    let fields = schema.fields.iter().map(|field| FieldSchema {
        name: field.name.clone(),
        data_type: field.data_type.clone(),
        nullable: true,
    });
    let schema = Schema {
        fields: fields.collect(),
    };
    crate::sql::binder::infer_expr_type(expression, &schema, &HashMap::new(), &[])
}
