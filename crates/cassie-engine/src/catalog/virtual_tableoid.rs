//! Lookup-only relation identity for a supported base PostgreSQL catalog.

use crate::sql::ast::QuerySource;
use crate::types::{DataType, FieldSchema, ObjectIdKind};
use cassie_catalog::builtin_identity::builtin_identities;

pub(crate) const NAME: &str = "tableoid";
pub(crate) const TYPE: DataType = DataType::ObjectId(ObjectIdKind::Oid);

pub(crate) fn oid(name: &str) -> Option<u32> {
    let relation = name.strip_prefix("pg_catalog.")?;
    // These catalogs have an existing ordinary column of this spelling.
    if matches!(relation, "pg_class" | "pg_type" | "pg_extension") {
        return None;
    }
    let identity = builtin_identities().relations.iter().find(|identity| {
        identity.namespace == "pg_catalog" && identity.name == relation && identity.kind == 'r'
    })?;
    super::virtual_views::schema_exists(name).then_some(identity.oid)
}

pub(crate) fn source_field(source: &QuerySource) -> Option<FieldSchema> {
    let name = match source {
        QuerySource::Collection(name) => name,
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            return source_field(source);
        }
        _ => return None,
    };
    oid(name)?;
    Some(FieldSchema {
        name: NAME.to_owned(),
        data_type: TYPE,
        nullable: true,
    })
}
