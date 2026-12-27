//! `JSON_VALUE`, `JSON_QUERY` and `IS JSON`.

use super::{path_error, path_function_borrowed, PathFunctionError, PathFunctionInputs};
use super::{CassieError, JsonFunction, QueryError, QueryExecutionControls, Value};
use crate::executor::filter::{cast_scalar, scalar_from_value};
use crate::types::DataType;
use cassie_runtime::DiagnosticError;

/// The arguments: document, path, target, and for an empty result and an error
/// the behavior with its `DEFAULT`.
struct Call<'a> {
    name: &'static str,
    target: &'a str,
    on_empty: (&'a str, &'a Value),
    on_error: (&'a str, &'a Value),
}

pub(super) fn evaluate(
    kind: JsonFunction,
    args: &[Value],
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, QueryError> {
    let query = kind == JsonFunction::SqlQuery;
    let name = if query { "JSON_QUERY" } else { "JSON_VALUE" };
    let [document, path, Value::String(target), Value::String(empty), empty_default, Value::String(error), error_default] =
        args
    else {
        return Err(QueryError::General(format!("invalid {name} arguments")));
    };
    if document.is_null() || path.is_null() {
        return Ok(Value::Null);
    }
    let call = Call {
        name,
        target,
        on_empty: (empty, empty_default),
        on_error: (error, error_default),
    };
    let items = match path_function_borrowed(
        JsonFunction::PathQueryArray,
        &PathFunctionInputs {
            document,
            path,
            variables: None,
            silent: None,
        },
        false,
        controls,
        None,
    ) {
        Ok(Value::Json(serde_json::Value::Array(items))) => items,
        Ok(_) => return Err(QueryError::General(format!("invalid {name} result"))),
        Err(PathFunctionError::Query(error)) => return Err(error),
        Err(PathFunctionError::Evaluation(error)) => return call.failed(path_error(&error)),
    };
    if let Some(controls) = controls {
        controls.check_interruption()?;
    }
    if items.is_empty() {
        return behavior(call.on_empty)
            .ok_or_else(|| diagnostic("22035", "no SQL/JSON item found for specified path"));
    }
    if query {
        call.query(items)
    } else {
        call.value(items, controls)
    }
}

fn diagnostic(state: &'static str, message: impl Into<String>) -> QueryError {
    CassieError::from(DiagnosticError::new(state, message.into())).into()
}

/// `None` when the behavior is `ERROR`.
fn behavior((word, default): (&str, &Value)) -> Option<Value> {
    match word {
        "error" => None,
        "array" => Some(Value::Json(serde_json::Value::Array(Vec::new()))),
        "object" => Some(Value::Json(serde_json::Value::Object(
            serde_json::Map::new(),
        ))),
        _ => Some(default.clone()),
    }
}

impl Call<'_> {
    fn failed(&self, error: QueryError) -> Result<Value, QueryError> {
        behavior(self.on_error).ok_or(error)
    }

    fn query(&self, mut items: Vec<serde_json::Value>) -> Result<Value, QueryError> {
        let wrap = match self.target {
            "always" => true,
            "conditional" => items.len() > 1,
            _ => false,
        };
        if wrap {
            return Ok(Value::Json(serde_json::Value::Array(items)));
        }
        match (items.pop(), items.is_empty()) {
            (Some(item), true) => Ok(Value::Json(item)),
            _ => self.failed(diagnostic(
                "22034",
                "JSON path expression in JSON_QUERY must return single item when no wrapper is requested",
            )),
        }
    }

    fn value(
        &self,
        mut items: Vec<serde_json::Value>,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Value, QueryError> {
        let text = match (items.pop(), items.is_empty()) {
            (Some(serde_json::Value::Null), true) => return Ok(Value::Null),
            (Some(serde_json::Value::String(text)), true) => text,
            // The text of a boolean, as its output function writes it.
            (Some(serde_json::Value::Bool(value)), true) => {
                if value { "t" } else { "f" }.to_owned()
            }
            (Some(item), true) if !item.is_array() && !item.is_object() => item.to_string(),
            (Some(_), true) => {
                return self.failed(diagnostic(
                    "2203F",
                    format!(
                        "JSON path expression in {} must return single scalar item",
                        self.name
                    ),
                ))
            }
            _ => {
                return self.failed(diagnostic(
                    "22034",
                    format!(
                        "JSON path expression in {} must return single scalar item",
                        self.name
                    ),
                ))
            }
        };
        let text = Value::String(text);
        if !self.target.eq_ignore_ascii_case("text") {
            // The call stands in a cast, whose error belongs to ON ERROR.
            let target = DataType::parse_sql(self.target).map_err(QueryError::General)?;
            if let Err(error) = cast_scalar(&scalar_from_value(&text), &target, controls) {
                return match error {
                    QueryError::Cassie(
                        CassieError::ResourceLimit(_)
                        | CassieError::QueryCanceled
                        | CassieError::DeadlineExceeded
                        | CassieError::RestDeadlineExceeded,
                    ) => Err(error),
                    error => self.failed(error),
                };
            }
        }
        Ok(text)
    }
}

/// `IS JSON`: whether a text is a document of the asked kind.
pub(super) fn is_json(
    args: &[Value],
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, QueryError> {
    let [input, Value::String(kind), Value::Bool(unique)] = args else {
        return Err(QueryError::General("invalid IS JSON arguments".into()));
    };
    let text = match input {
        Value::Null => return Ok(Value::Null),
        Value::Json(value) => {
            return Ok(Value::Bool(match kind.as_str() {
                "array" => value.is_array(),
                "object" => value.is_object(),
                "scalar" => !value.is_array() && !value.is_object(),
                _ => true,
            }))
        }
        Value::String(text) => text,
        _ => return Err(QueryError::General("IS JSON requires a text".into())),
    };
    let first = text.trim_start().as_bytes().first();
    let matches = match kind.as_str() {
        "array" => first == Some(&b'['),
        "object" => first == Some(&b'{'),
        "scalar" => !matches!(first, Some(b'[' | b'{')),
        _ => true,
    };
    if !matches {
        return Ok(Value::Bool(false));
    }
    match cassie_runtime::accounted::json_arena::parse_value_with_optional_controls(
        text.as_bytes(),
        controls,
    ) {
        Ok(_) => {}
        Err(cassie_runtime::accounted::json_arena::ValueParseError::Invalid) => {
            return Ok(Value::Bool(false))
        }
        Err(cassie_runtime::accounted::json_arena::ValueParseError::Controlled(error)) => {
            return Err(error.into())
        }
    }
    Ok(Value::Bool(
        !unique || cassie_expressions::json_unique_keys::validate(text).is_ok(),
    ))
}
