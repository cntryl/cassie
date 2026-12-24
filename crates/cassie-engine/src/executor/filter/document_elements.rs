//! A `json` or `jsonb` element of an array is a document. Expressions carry a
//! `jsonb` value as its text, so it is turned back where an array is built.

use crate::sql::ast::FunctionCall;
use crate::types::DataType;

use super::{Expr, Value};

/// The element of `ARRAY[...]` that `argument` gave. A `json` element keeps
/// its text, which `json` preserves.
pub(super) fn of_constructor(argument: &Expr, value: Value) -> Value {
    if gives_jsonb(argument) {
        document(value)
    } else {
        value
    }
}

/// Whether `call` is `ARRAY[...]` with `jsonb` elements. Their kind shows in
/// the expressions, so such a call is evaluated as written.
pub(super) fn builds_documents(call: &FunctionCall) -> bool {
    call.name == crate::sql::ast::ARRAY_CONSTRUCTOR_FUNCTION && call.args.iter().any(gives_jsonb)
}

fn gives_jsonb(argument: &Expr) -> bool {
    match argument {
        Expr::Cast { data_type, .. } => *data_type.flattened() == DataType::Jsonb,
        Expr::Function(call) => {
            crate::sql::functions::function(&call.name).is_some_and(|metadata| {
                matches!(
                    metadata.return_type,
                    crate::sql::functions::FunctionReturnType::Jsonb
                )
            })
        }
        _ => false,
    }
}

/// The element that a cast of an array converted to `element_type`.
pub(super) fn of_cast(element_type: &DataType, value: Value) -> Value {
    if *element_type == DataType::Jsonb {
        document(value)
    } else {
        value
    }
}

fn document(value: Value) -> Value {
    let Value::String(text) = value else {
        return value;
    };
    serde_json::from_str::<serde_json::Value>(&text).map_or(Value::String(text), Value::Json)
}
