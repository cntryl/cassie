//! Memory admission for text functions that return owned text.

use super::{QueryError, Value};
use crate::executor::filter::EvaluationMemory;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul};

/// `None` when `name` is none of these functions.
pub(super) fn evaluate(
    name: &str,
    args: &[Value],
    controls: Option<&QueryExecutionControls>,
    memory: Option<&EvaluationMemory>,
) -> Option<Result<Value, QueryError>> {
    match name {
        "concat" => Some(concat(args, controls, memory)),
        "lower" | "upper" => Some(case_text(name, args, controls, memory)),
        "substring" | "substr" | "trim" | "btrim" | "ltrim" | "rtrim" | "split_part" | "strpos"
        | "position" => {
            // Each of these returns a part of its first argument, or a number.
            let bytes = match args.first() {
                Some(Value::String(source)) => source.len(),
                _ => 0,
            };
            Some(with_owned_output(bytes, controls, memory, || {
                super::regex_functions::evaluate_substring(name, args, controls)
                    .or_else(|| super::text_selection::evaluate(name, args))
                    .expect("selected text builtin")
            }))
        }
        _ => None,
    }
}

fn concat(
    args: &[Value],
    controls: Option<&QueryExecutionControls>,
    memory: Option<&EvaluationMemory>,
) -> Result<Value, QueryError> {
    if args.is_empty() {
        return Err(QueryError::General("concat requires at least 1 arg".into()));
    }
    let mut output_bytes = 0;
    for value in args {
        if !matches!(value, Value::Null) {
            output_bytes = add(output_bytes, text_bytes_upper_bound(value)?)?;
        }
    }
    let scratch_bytes = args.iter().try_fold(0, |maximum, value| {
        if matches!(value, Value::Null) {
            Ok::<usize, QueryError>(maximum)
        } else {
            Ok(maximum.max(text_bytes_upper_bound(value)?))
        }
    })?;
    with_owned_output(add(output_bytes, scratch_bytes)?, controls, memory, || {
        let mut output = try_output(output_bytes, "concat")?;
        for value in args {
            if !matches!(value, Value::Null) {
                output.push_str(&super::to_text(value));
            }
        }
        Ok(Value::String(output))
    })
}

fn case_text(
    name: &str,
    args: &[Value],
    controls: Option<&QueryExecutionControls>,
    memory: Option<&EvaluationMemory>,
) -> Result<Value, QueryError> {
    super::require_arg_count(name, args, 1)?;
    let lower = name == "lower";
    let Value::String(source) = &args[0] else {
        return super::unary_nullable_text(name, args, |text| {
            Value::String(if lower {
                text.to_lowercase()
            } else {
                text.to_uppercase()
            })
        });
    };
    let output_bytes = source.chars().try_fold(0, |bytes, character| {
        let mapped: usize = if lower {
            character.to_lowercase().map(char::len_utf8).sum()
        } else {
            character.to_uppercase().map(char::len_utf8).sum()
        };
        add(bytes, mapped)
    })?;
    // A longer result outgrows its first buffer, and both exist during the copy.
    let workspace = if output_bytes > source.len() {
        mul(output_bytes, 3)?
    } else {
        source.len()
    };
    with_owned_output(workspace, controls, memory, || {
        Ok(Value::String(if lower {
            source.to_lowercase()
        } else {
            source.to_uppercase()
        }))
    })
}

fn with_owned_output(
    bytes: usize,
    controls: Option<&QueryExecutionControls>,
    memory: Option<&EvaluationMemory>,
    evaluate: impl FnOnce() -> Result<Value, QueryError>,
) -> Result<Value, QueryError> {
    if let Some(memory) = memory {
        let mut scope = memory.scope(bytes)?;
        let value = evaluate()?;
        if let Value::String(output) = &value {
            scope.ensure_admitted(output.capacity())?;
            scope.retain(output.capacity());
        }
        return Ok(value);
    }
    let _reservation: Option<QueryMemoryReservation> = controls
        .map(|controls| controls.reserve_query_memory(bytes))
        .transpose()?;
    evaluate()
}

fn text_bytes_upper_bound(value: &Value) -> Result<usize, QueryError> {
    Ok(match value {
        Value::Null => 0,
        Value::String(value) => value.len(),
        Value::Json(value) => cassie_runtime::memory::retained::serialized_json_bytes(value)?,
        Value::Bool(_) | Value::Int64(_) | Value::Float64(_) => 32,
        Value::Vector(vector) => add(mul(vector.values.len(), 32)?, 32)?,
        Value::Typed(_) | Value::Array(_) => add(
            mul(
                crate::executor::filter::cast_admission::value_workspace_bytes(value)?,
                8,
            )?,
            128,
        )?,
    })
}

fn try_output(capacity: usize, function: &str) -> Result<String, QueryError> {
    let mut output = String::new();
    output.try_reserve_exact(capacity).map_err(|error| {
        cassie_runtime::CassieError::ResourceLimit(format!(
            "unable to allocate {function} output: {error}"
        ))
    })?;
    Ok(output)
}
