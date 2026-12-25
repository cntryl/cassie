//! `pg_database_size`: the bytes that Midge holds for one database.

use super::privilege_functions::{can_connect, database_by_oid, database_named, object_oid};
use super::{require_arg_count, CassieSession, QueryError, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::{CassieError, DiagnosticError};
use cassie_storage::adapter::QueryStorageRequest;

pub(super) fn evaluate(
    name: &str,
    args: &[Value],
    session: Option<&CassieSession>,
    controls: Option<&QueryExecutionControls>,
) -> Option<Result<Value, QueryError>> {
    (name == "pg_database_size").then(|| {
        require_arg_count(name, args, 1)?;
        database_size(name, &args[0], session, controls)
    })
}

/// Midge does not publish the size of its files, so this is the sum of the keys
/// and values of the database, which a scan reads.
fn database_size(
    name: &str,
    argument: &Value,
    session: Option<&CassieSession>,
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, QueryError> {
    if argument.is_null() {
        return Ok(Value::Null);
    }
    let (session, (catalog, _, midge)) = session
        .and_then(|session| Some((session, session.sequence_context()?)))
        .ok_or_else(|| CassieError::Execution(format!("function '{name}' requires storage")))?;
    let database = match argument {
        Value::String(database) => database_named(&catalog, database)?,
        Value::Int64(oid) => {
            let oid = object_oid(*oid)?;
            database_by_oid(&catalog, oid).ok_or_else(|| {
                CassieError::from(DiagnosticError::new(
                    "42704",
                    format!("database with OID {oid} does not exist"),
                ))
            })?
        }
        _ => return Err(super::invalid_function_signature(name)),
    };
    if !can_connect(&catalog, session, &database.name)? {
        return Err(CassieError::from(DiagnosticError::new(
            "42501",
            format!("permission denied for database {}", database.name),
        ))
        .into());
    }
    let request = controls.map(QueryExecutionControls::storage_request);
    let bytes = midge.database_size(&database.name, request.as_ref())?;
    Ok(Value::Int64(i64::try_from(bytes).unwrap_or(i64::MAX)))
}
