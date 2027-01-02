//! Memory admission for text functions that return owned text.

use std::borrow::Cow;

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
    let texts = args
        .iter()
        .filter_map(|value| match value {
            Value::Null => None,
            Value::String(text) => Some(Cow::Borrowed(text.as_str())),
            other => Some(Cow::Owned(super::to_text(other))),
        })
        .collect::<Vec<_>>();
    let mut output_bytes = 0;
    let mut rendered_bytes = 0;
    for text in &texts {
        output_bytes = add(output_bytes, text.len())?;
        if let Cow::Owned(text) = text {
            rendered_bytes = add(rendered_bytes, text.capacity())?;
        }
    }
    with_owned_output(add(output_bytes, rendered_bytes)?, controls, memory, || {
        Ok(Value::String(texts.concat()))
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
