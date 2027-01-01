//! `pg_database_size` and the sizes of relations: the bytes that Midge holds.

use super::privilege_functions::{can_connect, database_by_oid, database_named, object_oid};
use super::{require_arg_count, CassieSession, QueryError, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::{CassieError, DiagnosticError};
use cassie_storage::adapter::{QueryStorageRequest, RelationParts};

pub(super) fn evaluate(
    name: &str,
    args: &[Value],
    session: Option<&CassieSession>,
    controls: Option<&QueryExecutionControls>,
) -> Option<Result<Value, QueryError>> {
    let parts = match name {
        "pg_database_size" => {
            return Some(
                require_arg_count(name, args, 1)
                    .and_then(|()| database_size(name, &args[0], session, controls)),
            );
        }
        "pg_table_size" | "pg_relation_size" => RelationParts::Rows,
        "pg_indexes_size" => RelationParts::Indexes,
        "pg_total_relation_size" => RelationParts::All,
        _ => return None,
    };
    Some(relation_size(name, args, parts, session, controls))
}

/// The keys and values of a table, of its indexes, or of one index. A relation
/// without storage of its own, such as a view, has none.
fn relation_size(
    name: &str,
    args: &[Value],
    parts: RelationParts,
    session: Option<&CassieSession>,
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, QueryError> {
    if args.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let is_main = match args {
        [_] => true,
        [_, Value::String(fork)] => match fork.as_str() {
            "main" => true,
            // The other files of a relation in PostgreSQL. There are none here.
            "fsm" | "vm" | "init" => false,
            _ => {
                return Err(CassieError::from(DiagnosticError::new(
                    "22023",
                    "invalid fork name".to_owned(),
                ))
                .into());
            }
        },
        _ => return Err(super::invalid_function_signature(name)),
    };
    let Some(oid) = super::super::object_ids::relation_argument(name, &args[0], session)? else {
        return Ok(Value::Null);
    };
    let (session, (catalog, _, midge)) = session
        .and_then(|session| Some((session, session.sequence_context()?)))
        .ok_or_else(|| CassieError::Execution(format!("function '{name}' requires storage")))?;
    let database = session.current_database();
    let holds = |relation: &str| {
        database
            .is_none_or(|database| crate::catalog::relation_belongs_to_database(relation, database))
    };
    let request = controls.map(QueryExecutionControls::storage_request);
    let bytes = if let Some(table) =
        catalog
            .list_collections_canonical()
            .into_iter()
            .find(|table| {
                holds(&table.name)
                    && crate::catalog::object_identity::stored_relation_oid(&catalog, &table.name)
                        == Some(oid)
            }) {
        midge.relation_size(&table.name, parts, request.as_ref())?
    } else if let Some(index) = catalog
        .logical_indexes_snapshot()
        .into_iter()
        .find(|index| {
            holds(&index.collection)
                && crate::catalog::object_identity::catalog_index_oid(index) == oid
        })
    {
        match parts {
            RelationParts::Indexes => 0,
            RelationParts::Rows | RelationParts::All => {
                midge.index_size(&index.collection, &index.name, request.as_ref())?
            }
        }
    } else if super::super::object_ids::relation_exists(oid, session)? {
        0
    } else {
        return Ok(Value::Null);
    };
    let bytes = if is_main { bytes } else { 0 };
    Ok(Value::Int64(i64::try_from(bytes).unwrap_or(i64::MAX)))
}

/// The files of Midge can hold old rows and lack new ones, so this sums the keys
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
