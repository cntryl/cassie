//! Truthful capabilities of the current statically linked Cassie runtime.
use super::{require_arg_count, CassieSession, QueryError, Value};
pub(super) fn evaluate(
    name: &str,
    args: &[Value],
    session: Option<&CassieSession>,
) -> Option<Result<Value, QueryError>> {
    let name = name.strip_prefix("pg_catalog.").unwrap_or(name);
    let expected = match name {
        "pg_my_temp_schema" => {
            let own = |()| Value::Int64(temporary_schemas(session).0);
            return Some(require_arg_count(name, args, 0).map(own));
        }
        "pg_is_other_temp_schema" => {
            return Some(require_arg_count(name, args, 1).and_then(|()| {
                let oid = crate::executor::filter::comment_functions::oid_argument(name, &args[0])?;
                Ok(oid.map_or(Value::Null, |oid| {
                    Value::Bool(temporary_schemas(session).1.contains(&i64::from(oid)))
                }))
            }));
        }
        "pg_is_in_recovery" | "pg_jit_available" | "pg_numa_available" | "unicode_version"
        | "current_query" => 0,
        "pg_column_compression" => 1,
        _ => return None,
    };
    Some(require_arg_count(name, args, expected).map(|()| {
        match name {
            "current_query" => session
                .and_then(CassieSession::statement_text)
                .map_or(Value::Null, |sql| Value::String(sql.to_owned())),
            "unicode_version" => {
                let (major, minor, patch) = std::char::UNICODE_VERSION;
                Value::String(format!("{major}.{minor}.{patch}"))
            }
            // SQL values are materialized ordinary carriers, not compressed PG
            // varlena datums. Midge's physical block codecs are a separate property.
            "pg_column_compression" => Value::Null,
            // Ready single-node queries have no archive-standby, JIT or NUMA runtime.
            _ => Value::Bool(false),
        }
    }))
}

/// The OID of the schema that holds the session's temporary tables, 0 without one,
/// and the OIDs of those of other sessions.
fn temporary_schemas(session: Option<&CassieSession>) -> (i64, Vec<i64>) {
    let Some((catalog, context)) = session.and_then(CassieSession::object_lookup_context) else {
        return (0, Vec::new());
    };
    let own = context
        .search_path
        .iter()
        .find(|schema| crate::catalog::is_temporary_schema(schema))
        .map(|schema| crate::catalog::canonical_schema_name(&context.database, schema));
    let schemas = crate::catalog::virtual_views::temporary_schema_oids(&catalog, &context.database);
    let (mine, others): (Vec<_>, Vec<_>) = schemas
        .into_iter()
        .partition(|(schema, _)| Some(schema) == own.as_ref());
    (
        mine.first().map_or(0, |(_, oid)| *oid),
        others.into_iter().map(|(_, oid)| oid).collect(),
    )
}
