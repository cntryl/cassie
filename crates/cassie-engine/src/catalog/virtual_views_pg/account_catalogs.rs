//! `pg_database` and `pg_roles`.

use super::{bool, bool_value, int, int_value, oid, string, text, VirtualRow};
use crate::catalog::{Catalog, DatabaseMeta, RoleMeta};
use crate::types::extended::ExtendedType;
use crate::types::{DataType, Value};

/// `pg_char_to_encoding('UTF8')`, the only encoding Cassie stores.
const UTF8_ENCODING: i64 = 6;
const DEFAULT_TABLESPACE: i64 = 1663;

pub(in crate::catalog) fn tablespace_schema() -> Vec<(String, DataType)> {
    vec![
        oid("oid"),
        ("spcname".to_owned(), DataType::Name),
        oid("spcowner"),
        (
            "spcacl".to_owned(),
            DataType::Array(Box::new(DataType::Text)),
        ),
        (
            "spcoptions".to_owned(),
            DataType::Array(Box::new(DataType::Text)),
        ),
    ]
}

pub(in crate::catalog) fn tablespace_rows() -> Vec<VirtualRow> {
    [(DEFAULT_TABLESPACE, "pg_default"), (1664, "pg_global")]
        .into_iter()
        .map(|(id, name)| {
            vec![
                int_value("oid", id),
                string("spcname", name),
                int_value("spcowner", super::postgres_role_oid()),
                ("spcacl".into(), Value::Null),
                ("spcoptions".into(), Value::Null),
            ]
        })
        .collect()
}

pub(in crate::catalog) fn database_schema() -> Vec<(String, DataType)> {
    vec![
        int("oid"),
        text("datname"),
        int("datdba"),
        int("encoding"),
        oid("dattablespace"),
        text("datcollate"),
        text("datctype"),
        text("datlocprovider"),
        text("daticulocale"),
        text("daticurules"),
        (
            "datacl".to_owned(),
            DataType::Array(Box::new(DataType::Text)),
        ),
    ]
}

pub(in crate::catalog) fn role_schema() -> Vec<(String, DataType)> {
    let timestamp = DataType::Extended(ExtendedType::TimestampTz { precision: None });
    vec![
        text("rolname"),
        bool("rolcanlogin"),
        bool("rolsuper"),
        oid("oid"),
        bool("rolinherit"),
        bool("rolcreaterole"),
        bool("rolcreatedb"),
        int("rolconnlimit"),
        ("rolvaliduntil".to_owned(), timestamp),
        bool("rolreplication"),
        bool("rolbypassrls"),
    ]
}

pub(in crate::catalog) fn database_rows(catalog: &Catalog) -> Vec<VirtualRow> {
    let mut rows = catalog
        .list_databases()
        .into_iter()
        .map(database_row)
        .collect::<Vec<_>>();
    rows.sort_by_key(super::row_sort_key);
    rows
}

pub(in crate::catalog) fn role_rows(catalog: &Catalog) -> Vec<VirtualRow> {
    catalog.list_roles().into_iter().map(role_row).collect()
}

fn database_row(database: DatabaseMeta) -> VirtualRow {
    vec![
        int_value("oid", super::database_oid(&database.name)),
        string("datname", database.name),
        int_value("datdba", super::postgres_role_oid()),
        int_value("encoding", UTF8_ENCODING),
        int_value("dattablespace", DEFAULT_TABLESPACE),
        string("datcollate", "C"),
        string("datctype", "C"),
        // The `C` collation is libc's; there is no ICU locale.
        string("datlocprovider", "c"),
        ("daticulocale".into(), Value::Null),
        ("daticurules".into(), Value::Null),
        ("datacl".into(), Value::Null),
    ]
}

/// Only the administrator creates roles and databases. No role replicates, has
/// a connection limit or expires.
fn role_row(role: RoleMeta) -> VirtualRow {
    let role_oid = crate::catalog::object_identity::catalog_role_oid(&role);
    vec![
        string("rolname", role.name),
        bool_value("rolcanlogin", role.can_login),
        bool_value("rolsuper", role.is_admin),
        (
            "oid".into(),
            role_oid.map_or(Value::Null, |oid| Value::Int64(i64::from(oid))),
        ),
        bool_value("rolinherit", true),
        bool_value("rolcreaterole", role.is_admin),
        bool_value("rolcreatedb", role.is_admin),
        int_value("rolconnlimit", -1),
        ("rolvaliduntil".into(), Value::Null),
        bool_value("rolreplication", false),
        bool_value("rolbypassrls", role.is_admin),
    ]
}

/// `pg_user`: the roles that can log in, under the names that clients of older
/// versions read.
pub(in crate::catalog) fn user_schema() -> Vec<(String, DataType)> {
    let timestamp = DataType::Extended(ExtendedType::TimestampTz { precision: None });
    vec![
        ("usename".to_owned(), DataType::Name),
        oid("usesysid"),
        bool("usecreatedb"),
        bool("usesuper"),
        bool("userepl"),
        bool("usebypassrls"),
        text("passwd"),
        ("valuntil".to_owned(), timestamp),
        (
            "useconfig".to_owned(),
            DataType::Array(Box::new(DataType::Text)),
        ),
    ]
}

pub(in crate::catalog) fn user_rows(catalog: &Catalog) -> Vec<VirtualRow> {
    let roles = catalog.list_roles().into_iter();
    roles
        .filter(|role| role.can_login)
        .map(|role| {
            let role_oid = crate::catalog::object_identity::catalog_role_oid(&role);
            vec![
                string("usename", role.name),
                (
                    "usesysid".into(),
                    role_oid.map_or(Value::Null, |oid| Value::Int64(i64::from(oid))),
                ),
                bool_value("usecreatedb", role.is_admin),
                bool_value("usesuper", role.is_admin),
                bool_value("userepl", false),
                bool_value("usebypassrls", role.is_admin),
                string("passwd", "********"),
                ("valuntil".into(), Value::Null),
                ("useconfig".into(), Value::Null),
            ]
        })
        .collect()
}
