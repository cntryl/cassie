//! Scalar signature introspection over Cassie's pinned PostgreSQL built-in
//! identities and the routines of the session's database.

use super::{QueryError, Value};
use crate::app::CassieSession;
use crate::catalog::object_identity::ObjectScope;

pub(super) fn evaluate(
    name: &str,
    args: &[Value],
    session: Option<&CassieSession>,
) -> Option<Result<Value, QueryError>> {
    let local_name = name.strip_prefix("pg_catalog.").unwrap_or(name);
    let format = match local_name {
        "pg_get_function_arguments" | "pg_get_function_identity_arguments" => {
            SignatureFormat::Arguments
        }
        "pg_get_function_result" => SignatureFormat::Result,
        _ => return None,
    };

    Some(evaluate_signature(name, args, format, session))
}

#[derive(Clone, Copy)]
enum SignatureFormat {
    Arguments,
    Result,
}

fn evaluate_signature(
    name: &str,
    args: &[Value],
    format: SignatureFormat,
    session: Option<&CassieSession>,
) -> Result<Value, QueryError> {
    if args.len() != 1 {
        return Err(QueryError::General(format!("{name} requires 1 arg")));
    }
    let Value::Int64(oid) = &args[0] else {
        return Ok(Value::Null);
    };
    let Ok(oid) = u32::try_from(*oid) else {
        return Ok(Value::Null);
    };
    let identities = cassie_catalog::builtin_identity::builtin_identities();
    let Some(function) = identities.proc_by_oid(oid) else {
        return Ok(user_signature(oid, format, session));
    };

    let display_type = |type_oid| {
        identities
            .type_by_oid(type_oid)
            .map(|metadata| metadata.display.clone())
    };
    let result = match format {
        SignatureFormat::Arguments => function
            .argument_types
            .iter()
            .map(|type_oid| display_type(*type_oid))
            .collect::<Option<Vec<_>>>()
            .map(|types| types.join(", ")),
        SignatureFormat::Result => display_type(function.return_type).map(|type_name| {
            if function.returns_set {
                format!("SETOF {type_name}")
            } else {
                type_name
            }
        }),
    };
    Ok(result.map_or(Value::Null, Value::String))
}

fn user_signature(oid: u32, format: SignatureFormat, session: Option<&CassieSession>) -> Value {
    session
        .and_then(CassieSession::object_lookup_context)
        .and_then(|(catalog, context)| {
            ObjectScope::new(&catalog, context.lookup_scope())
                .described_routines()
                .into_iter()
                .find(|routine| routine.oid == oid)
        })
        .and_then(|routine| match format {
            SignatureFormat::Arguments => Some(routine.arguments),
            SignatureFormat::Result => routine.result,
        })
        .map_or(Value::Null, Value::String)
}
