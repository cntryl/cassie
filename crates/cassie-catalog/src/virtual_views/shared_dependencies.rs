//! Shared dependencies backed by Cassie's recorded database CONNECT grants.

use crate::catalog::Catalog;
use crate::object_identity::catalog_role_oid;
use cassie_core::types::{DataType, ObjectIdKind};

use super::row::{int_value, oid_value, string_value};
use super::VirtualRow;

const PG_AUTHID_OID: i64 = 1260;
const PG_DATABASE_OID: i64 = 1262;

#[must_use]
pub fn schema() -> Vec<(String, DataType)> {
    vec![
        oid("dbid"),
        oid("classid"),
        oid("objid"),
        int("objsubid"),
        oid("refclassid"),
        oid("refobjid"),
        ("deptype".to_owned(), DataType::Char { length: Some(1) }),
    ]
}

#[must_use]
pub fn rows(catalog: &Catalog) -> Vec<VirtualRow> {
    let databases = catalog.list_databases();
    let mut rows = Vec::new();

    for role in catalog.list_roles() {
        let Some(role_oid) = catalog_role_oid(&role) else {
            continue;
        };
        let Some(granted_databases) = role.database_grants.as_ref() else {
            continue;
        };

        for granted_database in granted_databases {
            let Some(database) = databases
                .iter()
                .find(|database| database.name.eq_ignore_ascii_case(granted_database))
            else {
                continue;
            };

            rows.push(vec![
                oid_value("dbid", 0),
                oid_value("classid", PG_DATABASE_OID),
                oid_value(
                    "objid",
                    crate::virtual_views::pg::database_oid(&database.name),
                ),
                int_value("objsubid", 0),
                oid_value("refclassid", PG_AUTHID_OID),
                oid_value("refobjid", i64::from(role_oid)),
                string_value("deptype", "a"),
            ]);
        }
    }

    rows
}

fn oid(name: &str) -> (String, DataType) {
    (name.to_owned(), DataType::ObjectId(ObjectIdKind::Oid))
}

fn int(name: &str) -> (String, DataType) {
    (name.to_owned(), DataType::Int)
}
