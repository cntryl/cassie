//! Render the PostgreSQL defaults used by catalog metadata clients.

use super::{invalid_function_signature, require_arg_count, CassieSession, QueryError, Value};
use crate::executor::filter::object_ids;
use crate::types::SqlArray;
use cassie_runtime::DiagnosticError;

pub(super) fn evaluate(
    name: &str,
    args: &[Value],
    session: Option<&CassieSession>,
) -> Result<Value, QueryError> {
    require_arg_count(name, args, 2)?;
    let kind = match &args[0] {
        Value::Null => return Ok(Value::Null),
        Value::String(kind) => kind.as_str(),
        _ => return Err(invalid_function_signature(name)),
    };
    let Some(oid) = object_ids::oid_value(name, &args[1])? else {
        return Ok(Value::Null);
    };
    let (public, owner) = match kind {
        "c" => return Ok(Value::Array(SqlArray::empty())),
        "r" => ("", "arwdDxtm"),
        "s" => ("", "rwU"),
        "d" => ("Tc", "CTc"),
        "f" => ("X", "X"),
        "l" | "T" => ("U", "U"),
        "L" => ("", "rw"),
        "n" => ("", "UC"),
        "p" => ("", "sA"),
        "t" => ("", "C"),
        "F" | "S" => ("", "U"),
        _ => {
            return Err(QueryError::Cassie(
                DiagnosticError::new(
                    "XX000",
                    format!("unrecognized object type abbreviation: {kind}"),
                )
                .into(),
            ));
        }
    };
    let grantor = object_ids::with_scope(session, |scope| Ok(scope.role_name(oid)))?
        .map_or_else(|| oid.to_string(), role_label);
    let grantee = if oid == 0 { "" } else { &grantor };
    let public = (!public.is_empty()).then(|| Value::String(format!("={public}/{grantor}")));
    let entries = public
        .into_iter()
        .chain(std::iter::once(Value::String(format!(
            "{grantee}={owner}/{grantor}"
        ))))
        .collect();
    SqlArray::from_elements(entries)
        .map(Value::Array)
        .map_err(QueryError::General)
}

fn role_label(name: String) -> String {
    // ACL role spelling permits mixed case, leading digits, and SQL keywords.
    if name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        name
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}
