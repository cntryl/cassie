//! Selected `pg_depend` rows: sequence ownership, composites and extension membership.

use std::collections::HashMap;

use crate::catalog::{relation_belongs_to_database, relation_database_name, Catalog, SequenceMeta};
use cassie_core::types::{DataType, ObjectIdKind};

use super::row::{int_value, oid_value, string_value};
use super::VirtualRow;

use super::extension_dependencies as extension_members;

const PG_CLASS_OID: i64 = 1259;
const PG_TYPE_OID: i64 = 1247;

#[must_use]
pub fn schema() -> Vec<(String, DataType)> {
    vec![
        oid("classid"),
        oid("objid"),
        int("objsubid"),
        oid("refclassid"),
        oid("refobjid"),
        int("refobjsubid"),
        ("deptype".to_owned(), DataType::Char { length: Some(1) }),
    ]
}

/// The `pg_depend` rows. `column_number` gives the `pg_attribute.attnum` of a
/// table's column.
#[must_use]
pub fn rows(
    catalog: &Catalog,
    current_database: Option<&str>,
    column_number: &dyn Fn(&str, &str) -> Option<i64>,
) -> Vec<VirtualRow> {
    let mut rows = sequence_rows(catalog, current_database, column_number);
    rows.extend(extension_members::rows(catalog, current_database));
    rows.extend(composite_rows(catalog, current_database));
    rows
}

fn sequence_rows(
    catalog: &Catalog,
    current_database: Option<&str>,
    column_number: &dyn Fn(&str, &str) -> Option<i64>,
) -> Vec<VirtualRow> {
    catalog
        .list_sequences()
        .into_iter()
        .filter(|sequence| {
            current_database
                .is_none_or(|database| relation_belongs_to_database(&sequence.name, database))
        })
        .filter_map(|sequence| dependency_row(catalog, &sequence, current_database, column_number))
        .collect()
}

fn dependency_row(
    catalog: &Catalog,
    sequence: &SequenceMeta,
    current_database: Option<&str>,
    column_number: &dyn Fn(&str, &str) -> Option<i64>,
) -> Option<VirtualRow> {
    let owner = sequence.owned_by.as_ref()?;
    if current_database
        .is_some_and(|database| !relation_belongs_to_database(&owner.table, database))
    {
        return None;
    }

    catalog.get_collection(&owner.table)?;
    let field_ordinal = column_number(&owner.table, &owner.column)?;
    let owner_oid = crate::virtual_views::pg::relation_oid(catalog, &owner.table);
    let sequence_oid = crate::virtual_views::pg::relation_oid(catalog, &sequence.name);
    let identity = catalog
        .get_constraint(&owner.table, &owner.column)
        .is_some_and(|constraint| constraint.identity.is_some());

    Some(vec![
        oid_value("classid", PG_CLASS_OID),
        oid_value("objid", sequence_oid),
        int_value("objsubid", 0),
        oid_value("refclassid", PG_CLASS_OID),
        oid_value("refobjid", owner_oid),
        int_value("refobjsubid", field_ordinal),
        string_value("deptype", if identity { "i" } else { "a" }),
    ])
}

fn composite_rows(catalog: &Catalog, current_database: Option<&str>) -> Vec<VirtualRow> {
    let composites = current_database.map_or_else(
        || catalog.list_composite_types(),
        |database| catalog.list_composite_types_for_database(database),
    );
    let mut visible = HashMap::<String, HashMap<u32, u32>>::new();
    for metadata in &composites {
        visible
            .entry(metadata.database.clone())
            .or_default()
            .insert(metadata.type_oid(), metadata.array_oid());
    }
    for (name, _, descriptor) in
        crate::user_types::list_relation_row_types(catalog, current_database)
    {
        let database = relation_database_name(&name)
            .unwrap_or_else(|| current_database.unwrap_or_default().to_owned());
        visible
            .entry(database)
            .or_default()
            .insert(descriptor.oid, descriptor.array_oid);
    }
    let mut rows = Vec::new();
    for metadata in &composites {
        let relation_oid = i64::from(metadata.relation_oid());
        let type_oid = i64::from(metadata.type_oid());
        let array_oid = i64::from(metadata.array_oid());
        rows.push(composite_dependency(
            PG_CLASS_OID,
            relation_oid,
            0,
            type_oid,
            "i",
        ));
        rows.push(composite_dependency(
            PG_TYPE_OID,
            array_oid,
            0,
            type_oid,
            "i",
        ));

        let positions = metadata.descriptor().physical_positions();
        for (field, position) in metadata.fields.iter().zip(positions) {
            let (reference, is_array) = match &field.data_type {
                DataType::Composite(reference) => (reference, false),
                DataType::Array(element) => match element.as_ref() {
                    DataType::Composite(reference) => (reference, true),
                    _ => continue,
                },
                _ => continue,
            };
            // Object IDs are stable across renames, but must be matched within
            // the owning database because numeric IDs may be reused elsewhere.
            if relation_database_name(&reference.qualified_name)
                .is_some_and(|database| database != metadata.database)
            {
                continue;
            }
            let Some(array_oid) = visible
                .get(&metadata.database)
                .and_then(|types| types.get(&reference.oid))
            else {
                continue;
            };
            let target_oid = if is_array { *array_oid } else { reference.oid };
            if target_oid == 0 || i64::from(target_oid) != field.data_type.type_oid() {
                continue;
            }
            let ordinal = i64::try_from(position + 1).unwrap_or(i64::MAX);
            rows.push(composite_dependency(
                PG_CLASS_OID,
                relation_oid,
                ordinal,
                i64::from(target_oid),
                "n",
            ));
        }
    }
    rows
}

fn composite_dependency(
    class_oid: i64,
    object_oid: i64,
    ordinal: i64,
    target_oid: i64,
    dependency_type: &str,
) -> VirtualRow {
    vec![
        oid_value("classid", class_oid),
        oid_value("objid", object_oid),
        int_value("objsubid", ordinal),
        oid_value("refclassid", PG_TYPE_OID),
        oid_value("refobjid", target_oid),
        int_value("refobjsubid", 0),
        string_value("deptype", dependency_type),
    ]
}

fn oid(name: &str) -> (String, DataType) {
    (name.to_owned(), DataType::ObjectId(ObjectIdKind::Oid))
}

fn int(name: &str) -> (String, DataType) {
    (name.to_owned(), DataType::Int)
}
