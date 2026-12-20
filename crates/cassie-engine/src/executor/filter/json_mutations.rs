//! Bounded JSON formatting and finite TEXT[] mutations.
use super::super::json_delete::{format_ordered_document, DocumentFormat};
use super::{QueryError, Value};
use crate::sql::functions::{self, json::JsonFunction, FunctionId};
use crate::types::{extended::TypeInputError, DataType};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, mul};
use cassie_runtime::CassieError;

use cassie_expressions::json::mutation_paths as paths;

pub(super) fn evaluate(
    name: &str,
    args: &[Value],
    controls: Option<&QueryExecutionControls>,
    owner: Option<&super::super::EvaluationMemory>,
) -> Option<Result<Value, QueryError>> {
    let metadata = functions::function(name)?;
    let FunctionId::Json(kind) = metadata.id else {
        return None;
    };
    if !matches!(
        kind,
        JsonFunction::Set
            | JsonFunction::SetLax
            | JsonFunction::Insert
            | JsonFunction::StripNulls(_)
            | JsonFunction::Pretty
    ) {
        return None;
    }
    if !metadata.arity.matches(args.len()) {
        return Some(Err(CassieError::Execution(format!(
            "function {name}(invalid arity) does not exist"
        ))
        .into()));
    }
    Some(run(kind, args, controls, owner))
}

fn run(
    kind: JsonFunction,
    args: &[Value],
    controls: Option<&QueryExecutionControls>,
    owner: Option<&super::super::EvaluationMemory>,
) -> Result<Value, QueryError> {
    check(controls)?;
    let lax = kind == JsonFunction::SetLax;
    if args
        .iter()
        .enumerate()
        .any(|(index, value)| matches!(value, Value::Null) && (!lax || matches!(index, 0 | 1 | 3)))
    {
        return Ok(Value::Null);
    }
    if lax
        && args
            .get(4)
            .is_some_and(|value| matches!(value, Value::Null))
    {
        return Err(treatment_error());
    }
    let mut bound = 0;
    let mut output = 0;
    for (index, value) in args.iter().enumerate() {
        let bytes = match value {
            Value::String(text) => text.len(),
            Value::Json(value) => cassie_runtime::memory::retained::serialized_json_bytes(value)?,
            _ => 64,
        };
        bound = add(bound, bytes)?;
        let native_document = index == 0 && kind != JsonFunction::StripNulls(false)
            || index == 2
                && matches!(
                    kind,
                    JsonFunction::Set | JsonFunction::SetLax | JsonFunction::Insert
                );
        let encoded = if native_document {
            match value {
                Value::String(text) => {
                    crate::types::jsonb::input_text_len(text).map_err(CassieError::TypeInput)?
                }
                Value::Json(value) => {
                    crate::types::jsonb::text_len(value).map_err(CassieError::TypeInput)?
                }
                _ => bytes,
            }
        } else {
            bytes
        };
        output = add(output, encoded)?;
    }
    let scratch = add(
        mul(
            cassie_runtime::accounted::json::serialized_decode_bytes(bound)?,
            2,
        )?,
        mul(output.max(8), 8)?,
    )?;
    let memory = controls
        .map(|controls| controls.reserve_query_memory(scratch))
        .transpose()?;
    let result = match kind {
        JsonFunction::Pretty => {
            let source = super::json_functions::json_text(&args[0])?;
            let canonical = crate::types::jsonb::canonical_with_controls(&source, controls)?;
            format_ordered_document(&canonical, DocumentFormat::Pretty, controls).map(Value::String)
        }
        JsonFunction::StripNulls(binary) => {
            let source = super::json_functions::json_text(&args[0])?;
            let document = format_ordered_document(
                &source,
                DocumentFormat::StripNulls {
                    arrays: flag(args.get(1), false)?,
                },
                controls,
            )?;
            if binary {
                canonical(&document, controls)
            } else {
                Ok(Value::String(document))
            }
        }
        JsonFunction::Set | JsonFunction::SetLax | JsonFunction::Insert => {
            mutate(kind, args, controls)
        }
        _ => unreachable!("finite JSON function dispatch"),
    }?;
    super::json_result_owner::retain_output(
        result,
        memory,
        owner,
        controls,
        "JSON mutation owner uses a different query tracker",
    )
}

fn mutate(
    kind: JsonFunction,
    args: &[Value],
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, QueryError> {
    let mut document = parse(&args[0], controls)?;
    let path_text = match &args[1] {
        Value::Array(path) => crate::types::array_value::format_text(path, &DataType::Text)
            .ok_or_else(|| {
                CassieError::InvalidParameterValue("JSON path must be a text array".into())
            })?,
        value => super::json_functions::json_text(value)?,
    };
    let path = crate::types::array::parse_text_array(&path_text, &DataType::Text)
        .map_err(|error| CassieError::ArrayInput(error.to_string()))?;
    let path = path.as_array().ok_or_else(|| {
        CassieError::InvalidParameterValue("JSON path must be a text array".into())
    })?;
    let option = flag(args.get(3), kind != JsonFunction::Insert)?;
    let (replacement, mode) = if kind == JsonFunction::SetLax && matches!(args[2], Value::Null) {
        match args.get(4) {
            None => (Some(serde_json::Value::Null), paths::Mode::Set(option)),
            Some(Value::String(treatment)) if treatment == "use_json_null" => {
                (Some(serde_json::Value::Null), paths::Mode::Set(option))
            }
            Some(Value::String(treatment)) if treatment == "delete_key" => {
                (None, paths::Mode::Delete)
            }
            Some(Value::String(treatment)) if treatment == "return_target" => {
                return formatted(&document, controls)
            }
            Some(Value::String(treatment)) if treatment == "raise_exception" => {
                return Err(CassieError::TypeInput(TypeInputError::new(
                    "22004",
                    "JSON value must not be null".into(),
                ))
                .into())
            }
            _ => return Err(treatment_error()),
        }
    } else {
        let replacement = Some(parse(&args[2], controls)?);
        (
            replacement,
            if kind == JsonFunction::Insert {
                paths::Mode::Insert(option)
            } else {
                paths::Mode::Set(option)
            },
        )
    };
    paths::apply(&mut document, path, replacement, mode, controls)?;
    formatted(&document, controls)
}

fn parse(
    value: &Value,
    controls: Option<&QueryExecutionControls>,
) -> Result<serde_json::Value, QueryError> {
    match value {
        Value::Json(value) => Ok(value.clone()),
        value => {
            let text = super::json_functions::json_text(value)?;
            let parsed = if let Some(controls) = controls {
                cassie_runtime::accounted::json_arena::parse_value_in_reserved_memory(
                    text.as_bytes(),
                    controls,
                )
            } else {
                let parsed =
                    cassie_runtime::accounted::json_arena::parse_value_with_optional_controls(
                        text.as_bytes(),
                        None,
                    )
                    .map_err(|error| mutation_parse_error(error, text.as_bytes()))?;
                return Ok(parsed.get().clone());
            };
            parsed.map_err(|error| mutation_parse_error(error, text.as_bytes()))
        }
    }
}

fn mutation_parse_error(
    error: cassie_runtime::accounted::json_arena::ValueParseError,
    input: &[u8],
) -> QueryError {
    match error {
        cassie_runtime::accounted::json_arena::ValueParseError::Invalid => {
            QueryError::General(format!(
                "invalid JSON document: {}",
                cassie_runtime::accounted::json_arena::syntax_error(input)
            ))
        }
        cassie_runtime::accounted::json_arena::ValueParseError::Controlled(error) => error.into(),
    }
}
fn flag(value: Option<&Value>, default: bool) -> Result<bool, QueryError> {
    match value {
        None => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        _ => Err(
            CassieError::InvalidParameterValue("JSON function flag must be boolean".into()).into(),
        ),
    }
}
fn canonical(
    document: &str,
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, QueryError> {
    check(controls)?;
    let document = crate::types::jsonb::canonical_with_controls(document, controls)?;
    check(controls)?;
    Ok(Value::String(document))
}
fn formatted(
    document: &serde_json::Value,
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, QueryError> {
    check(controls)?;
    let document = crate::types::jsonb::format(document).map_err(CassieError::TypeInput)?;
    check(controls)?;
    Ok(Value::String(document))
}
fn treatment_error() -> QueryError {
    CassieError::InvalidParameterValue(
        "null_value_treatment must be delete_key, return_target, use_json_null, or raise_exception"
            .into(),
    )
    .into()
}
fn check(controls: Option<&QueryExecutionControls>) -> Result<(), QueryError> {
    controls.map_or(Ok(()), |controls| {
        controls.check_interruption().map_err(Into::into)
    })
}

#[cfg(test)]
#[path = "json_mutation_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "json_mutation_owner_tests.rs"]
mod owner_tests;
