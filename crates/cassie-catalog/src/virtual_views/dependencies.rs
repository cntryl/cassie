//! Selected `pg_depend` rows: sequence ownership and extension membership.

use crate::catalog::{relation_belongs_to_database, Catalog, SequenceMeta};
use cassie_core::types::{DataType, ObjectIdKind};

use super::row::{int_value, oid_value, string_value};
use super::VirtualRow;

use super::extension_dependencies as extension_members;

const PG_CLASS_OID: i64 = 1259;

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

fn oid(name: &str) -> (String, DataType) {
    (name.to_owned(), DataType::ObjectId(ObjectIdKind::Oid))
}

fn int(name: &str) -> (String, DataType) {
    (name.to_owned(), DataType::Int)
}
