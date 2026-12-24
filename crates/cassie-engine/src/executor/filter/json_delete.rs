//! Selected JSONB text-key deletion over Cassie's existing JSON carrier.
use super::json_document::{
    format_object, format_value as format_raw_json, parse_array as parse_raw_array, parse_object,
    parse_value, raw_value,
};
use super::{QueryError, ScalarValue};
use crate::types::{array, extended::TypeInputError, DataType};
use cassie_runtime::CassieError;
use serde_json::value::RawValue;
use serde_json::Value as JsonValue;

#[cfg(test)]
#[path = "json_delete_compatibility_tests.rs"]
mod compatibility_tests;

#[path = "json_delete_raw_scan.rs"]
mod raw_scan;

pub(super) use raw_scan::ordered_format::{
    format as format_ordered_document, Format as DocumentFormat,
};

#[path = "json_delete_owned_path.rs"]
pub(super) mod owned_path;

pub(super) fn controlled_extraction(
    document: &ScalarValue,
    selector: &ScalarValue,
    path: bool,
    as_text: bool,
    jsonb: bool,
    controls: &cassie_runtime::controls::QueryExecutionControls,
    owner: &super::EvaluationMemory,
) -> Result<Option<ScalarValue>, QueryError> {
    let operator = super::binary_expr::JsonOperator {
        path,
        as_text,
        jsonb,
    };
    raw_scan::extract::evaluate(document, selector, operator, controls, owner)
}

pub(super) use raw_scan::extract::{render_part, select_constant, select_part, ConstantSelector};
pub(crate) use raw_scan::extract::{Document, Selection};

pub(super) fn controlled_function_extraction(
    document: &str,
    segments: &[crate::types::Value],
    as_text: bool,
    jsonb: bool,
    controls: &cassie_runtime::controls::QueryExecutionControls,
    owner: &super::EvaluationMemory,
) -> Result<ScalarValue, QueryError> {
    raw_scan::extract::evaluate_function_path(document, segments, as_text, jsonb, controls, owner)
}

#[cfg(test)]
pub(crate) fn cancel_raw_scan_once(
    handle: Option<cassie_runtime::controls::QueryCancellationHandle>,
) {
    raw_scan::cancel_scan_once(handle);
}

#[cfg(test)]
pub(crate) fn cancel_function_path_scan_once(
    handle: cassie_runtime::controls::QueryCancellationHandle,
) {
    raw_scan::extract::cancel_function_scan_once(handle);
}
#[cfg(test)]
pub(super) fn cancel_function_path_copy_once(
    handle: cassie_runtime::controls::QueryCancellationHandle,
) {
    raw_scan::extract::cancel_function_copy_once(handle);
}

#[cfg(test)]
thread_local! {
    static CANCEL_AFTER_OWNED_PATH: std::cell::RefCell<Option<cassie_runtime::controls::QueryCancellationHandle>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn cancel_after_owned_path_once(
    handle: cassie_runtime::controls::QueryCancellationHandle,
) {
    CANCEL_AFTER_OWNED_PATH.with(|slot| *slot.borrow_mut() = Some(handle));
}

pub(super) fn after_owned_path(
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<(), QueryError> {
    #[cfg(test)]
    CANCEL_AFTER_OWNED_PATH.with(|slot| {
        if let Some(handle) = slot.borrow_mut().take() {
            handle.cancel();
        }
    });
    controls.check_interruption().map_err(Into::into)
}

fn controlled_head(
    document: &str,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<Option<char>, QueryError> {
    for character in document.chars() {
        controls.check_interruption()?;
        if !character.is_whitespace() {
            return Ok(Some(character));
        }
    }
    Ok(None)
}

pub(super) fn adopt_output(
    output: cassie_runtime::accounted::compact_json::OwnedJsonText,
    owner: &super::EvaluationMemory,
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<ScalarValue, QueryError> {
    let (text, memory) = output.into_parts();
    if !memory.belongs_to(controls) || !owner.belongs_to(controls) {
        drop(text);
        drop(memory);
        return Err(CassieError::ResourceLimit(
            "JSON deletion owner uses a different query tracker".into(),
        )
        .into());
    }
    owner.adopt(memory);
    Ok(ScalarValue::Json(text))
}

pub(super) fn controlled_concatenation(
    left: &str,
    right: &str,
    controls: &cassie_runtime::controls::QueryExecutionControls,
    owner: &super::EvaluationMemory,
) -> Result<ScalarValue, QueryError> {
    let output = raw_scan::concat::concatenate(left, right, controls)
        .map_err(raw_scan::render::RenderError::into_query_error)?;
    adopt_output(output, owner, controls)
}

pub(super) fn controlled_containment_objects(
    candidate: &str,
    required: &str,
    controls: &cassie_runtime::controls::QueryExecutionControls,
    after_scalar: &mut impl FnMut(bool),
) -> Result<Option<bool>, QueryError> {
    raw_scan::containment::evaluate(candidate, required, controls, after_scalar)
}

pub(super) use raw_scan::array_containment::{ArrayPair, ArrayStep};
pub(super) use raw_scan::containment_token::copy as containment_raw_copy;

#[cfg(test)]
pub(super) fn cancel_containment_token_scan_once(
    handle: cassie_runtime::controls::QueryCancellationHandle,
) {
    raw_scan::containment_token::cancel_scan_once(handle);
}

#[cfg(test)]
pub(super) fn cancel_containment_token_copy_once(
    handle: cassie_runtime::controls::QueryCancellationHandle,
    copy_number: usize,
) {
    raw_scan::containment_token::cancel_copy_once(handle, copy_number);
}
pub(super) use raw_scan::nested_containment::{ObjectPair, ObjectStep};

#[cfg(test)]
pub(super) fn cancel_containment_array_move_once(
    handle: cassie_runtime::controls::QueryCancellationHandle,
) {
    raw_scan::array_containment::cancel_move_once(handle);
}

#[cfg(test)]
pub(super) fn cancel_nested_object_index_once(
    handle: cassie_runtime::controls::QueryCancellationHandle,
) {
    raw_scan::containment::cancel_sort_once(handle);
}

#[cfg(test)]
pub(super) fn cancel_containment_key_sort_once(
    handle: cassie_runtime::controls::QueryCancellationHandle,
) {
    raw_scan::containment::cancel_sort_once(handle);
}

#[cfg(test)]
pub(super) fn cancel_containment_key_compare_once(
    handle: cassie_runtime::controls::QueryCancellationHandle,
) {
    raw_scan::containment::cancel_compare_once(handle);
}

#[cfg(test)]
pub(super) fn cancel_concat_after_copy_once(
    handle: cassie_runtime::controls::QueryCancellationHandle,
) {
    raw_scan::concat::cancel_after_copy_once(handle);
}

pub(super) fn controlled_operator(
    left: &ScalarValue,
    right: &ScalarValue,
    controls: &cassie_runtime::controls::QueryExecutionControls,
    owner: &super::EvaluationMemory,
) -> Result<Option<ScalarValue>, QueryError> {
    use raw_scan::render;
    if matches!(left, ScalarValue::Null) || matches!(right, ScalarValue::Null) {
        return Ok(Some(ScalarValue::Null));
    }
    reject_multidimensional_array(right)?;
    let document = json_document(left)?;
    if let ScalarValue::Json(text) = right {
        let output = if let Some(path) = owned_path::parse(text, controls)? {
            after_owned_path(controls)?;
            match controlled_head(document, controls)? {
                Some('{') => render::render_object_without_keys(document, path.values(), controls),
                Some('[') => render::render_array_without_keys(document, path.values(), controls),
                _ => return Err(invalid_parameter("cannot delete from scalar")),
            }
        } else if let Some(path) =
            cassie_runtime::accounted::json_arena::parse_text_array_candidate(text, controls)?
        {
            after_owned_path(controls)?;
            match controlled_head(document, controls)? {
                Some('{') => render::render_object_without_arena_keys(document, &path, controls),
                Some('[') => render::render_array_without_arena_keys(document, &path, controls),
                _ => return Err(invalid_parameter("cannot delete from scalar")),
            }
        } else {
            return Ok(None);
        }
        .map_err(render::RenderError::into_query_error)?;
        return adopt_output(output, owner, controls).map(Some);
    }
    if !matches!(
        right,
        ScalarValue::Str(_) | ScalarValue::Int(_) | ScalarValue::Array(_)
    ) {
        return Ok(None);
    }
    if let ScalarValue::Array(array) = right {
        render::native_keys_valid(array.elements(), controls)
            .map_err(render::RenderError::into_query_error)?;
    }
    let head = controlled_head(document, controls)?;
    let output = match (head, right) {
        (Some('{'), ScalarValue::Str(key)) => {
            render::render_object_without_key(document, key, controls)
        }
        (Some('['), ScalarValue::Str(key)) => {
            render::render_array_without_text(document, key, controls)
        }
        (Some('['), ScalarValue::Int(index)) => {
            render::render_array_without_index(document, *index, controls)
        }
        (Some('{'), ScalarValue::Int(_)) => {
            return Err(invalid_parameter(
                "cannot delete from object using integer index",
            ))
        }
        (Some('{'), ScalarValue::Array(array)) => {
            render::render_object_without_native_keys(document, array.elements(), controls)
        }
        (Some('['), ScalarValue::Array(array)) => {
            render::render_array_without_native_keys(document, array.elements(), controls)
        }
        (_, ScalarValue::Str(_) | ScalarValue::Int(_) | ScalarValue::Array(_)) => {
            return Err(invalid_parameter("cannot delete from scalar"))
        }
        _ => return Ok(None),
    }
    .map_err(render::RenderError::into_query_error)?;
    adopt_output(output, owner, controls).map(Some)
}

pub(super) fn controlled_path(
    left: &ScalarValue,
    right: &ScalarValue,
    controls: &cassie_runtime::controls::QueryExecutionControls,
    owner: &super::EvaluationMemory,
) -> Result<Option<ScalarValue>, QueryError> {
    if matches!(left, ScalarValue::Null) || matches!(right, ScalarValue::Null) {
        return Ok(Some(ScalarValue::Null));
    }
    reject_multidimensional_array(right)?;
    let document = json_document(left)?;
    let output = match right {
        ScalarValue::Array(array) => {
            raw_scan::render::path::render_native_path(document, array.elements(), controls)
        }
        ScalarValue::Str(text) | ScalarValue::Json(text) => {
            if let Some(path) = owned_path::parse(text, controls)? {
                after_owned_path(controls)?;
                raw_scan::render::path::render_path(document, path.values(), controls)
            } else if let Some(path) =
                cassie_runtime::accounted::json_arena::parse_text_array_candidate(text, controls)?
            {
                after_owned_path(controls)?;
                raw_scan::render::path::render_arena_path(document, &path, controls)
            } else {
                return Ok(None);
            }
        }
        _ => return Ok(None),
    }
    .map_err(raw_scan::render::RenderError::into_query_error)?;
    adopt_output(output, owner, controls).map(Some)
}

pub(super) fn delete_operator(
    left: &ScalarValue,
    right: &ScalarValue,
) -> Result<ScalarValue, QueryError> {
    if matches!(left, ScalarValue::Null) || matches!(right, ScalarValue::Null) {
        return Ok(ScalarValue::Null);
    }
    reject_multidimensional_array(right)?;
    let document = json_document(left)?;
    match right {
        ScalarValue::Str(key) => delete_text(document, key),
        ScalarValue::Int(index) => delete_integer(document, *index),
        ScalarValue::Json(_) | ScalarValue::Array(_) => delete_text_array(document, right),
        _ => Err(unsupported_subtraction_operand()),
    }
}

pub(super) fn delete_path(
    left: &ScalarValue,
    right: &ScalarValue,
) -> Result<ScalarValue, QueryError> {
    if matches!(left, ScalarValue::Null) || matches!(right, ScalarValue::Null) {
        return Ok(ScalarValue::Null);
    }
    reject_multidimensional_array(right)?;
    let document = json_document(left)?;
    let path = text_array(right)?;
    if !matches!(document.trim_start().as_bytes().first(), Some(b'{' | b'[')) {
        return Err(invalid_parameter("cannot delete path in scalar"));
    }
    let raw = parse_value(document)?;
    let container = raw.get().trim();
    let empty = container[1..container.len() - 1].trim().is_empty();
    if empty {
        return format_raw_json(&raw).map(ScalarValue::Json);
    }
    let value = delete_json_path(&raw, &path, 1)?;
    Ok(ScalarValue::Json(value))
}

fn reject_multidimensional_array(value: &ScalarValue) -> Result<(), QueryError> {
    if matches!(value, ScalarValue::Array(array) if array.dimensions().len() > 1) {
        return Err(type_input_error(
            "2202E",
            "wrong number of array subscripts".into(),
        ));
    }
    Ok(())
}

fn json_document(value: &ScalarValue) -> Result<&str, QueryError> {
    match value {
        ScalarValue::Json(document) => Ok(document),
        _ => Err(invalid_parameter("cannot delete from scalar")),
    }
}

fn delete_text(document: &str, key: &str) -> Result<ScalarValue, QueryError> {
    let value = match document.trim_start().as_bytes().first() {
        Some(b'{') => delete_object_key(document, key)?,
        Some(b'[') => delete_array_strings(document, key)?,
        _ => {
            return Err(invalid_parameter("cannot delete from scalar"));
        }
    };
    Ok(ScalarValue::Json(value))
}

fn delete_integer(document: &str, index: i64) -> Result<ScalarValue, QueryError> {
    let value = match document.trim_start().as_bytes().first() {
        Some(b'[') => {
            let values = parse_raw_array(document)?;
            let index = normalize_array_index(index, values.len());
            format_array(values, index.map(ArrayRemoval::Index).as_ref())?
        }
        Some(b'{') => {
            return Err(invalid_parameter(
                "cannot delete from object using integer index",
            ));
        }
        _ => return Err(invalid_parameter("cannot delete from scalar")),
    };
    Ok(ScalarValue::Json(value))
}

fn delete_text_array(document: &str, right: &ScalarValue) -> Result<ScalarValue, QueryError> {
    let keys = text_array(right)?;
    let keys = keys.into_iter().flatten().collect::<Vec<_>>();
    let value = match document.trim_start().as_bytes().first() {
        Some(b'{') => {
            let mut fields = parse_object(document)?.0;
            for key in &keys {
                fields.remove(key);
            }
            format_object(fields)?
        }
        Some(b'[') => format_array(parse_raw_array(document)?, Some(&ArrayRemoval::Keys(&keys)))?,
        _ => return Err(invalid_parameter("cannot delete from scalar")),
    };
    Ok(ScalarValue::Json(value))
}

fn text_array(value: &ScalarValue) -> Result<Vec<Option<String>>, QueryError> {
    if let ScalarValue::Array(array) = value {
        return array
            .elements()
            .iter()
            .map(|value| match value {
                crate::types::Value::String(text) => Ok(Some(text.clone())),
                crate::types::Value::Null => Ok(None),
                _ => Err(unsupported_subtraction_operand()),
            })
            .collect();
    }
    let (ScalarValue::Json(text) | ScalarValue::Str(text)) = value else {
        return Err(unsupported_subtraction_operand());
    };
    let array = array::parse_text_array(text, &DataType::Text)
        .map_err(|error| QueryError::Cassie(CassieError::ArrayInput(error.to_string())))?;
    let Some(values) = array.as_array() else {
        return Err(unsupported_subtraction_operand());
    };
    values
        .iter()
        .map(|value| match value {
            JsonValue::String(value) => Ok(Some(value.clone())),
            JsonValue::Null => Ok(None),
            _ => Err(unsupported_subtraction_operand()),
        })
        .collect()
}

fn normalize_array_index(index: i64, length: usize) -> Option<usize> {
    let length = i64::try_from(length).ok()?;
    let index = if index < 0 {
        index.checked_add(length)?
    } else {
        index
    };
    if index < 0 || index >= length {
        return None;
    }
    usize::try_from(index).ok()
}

fn delete_json_path(
    value: &RawValue,
    path: &[Option<String>],
    position: usize,
) -> Result<String, QueryError> {
    let Some((head, tail)) = path.split_first() else {
        return format_raw_json(value);
    };
    let head = head.as_ref().ok_or_else(|| {
        type_input_error(
            "22004",
            format!("path element at position {position} is null"),
        )
    })?;
    match value.get().trim_start().as_bytes().first() {
        Some(b'{') => {
            let mut fields = parse_object(value.get())?.0;
            if tail.is_empty() {
                fields.remove(head);
            } else if let Some(nested) = fields.remove(head) {
                let rewritten = delete_json_path(&nested, tail, position + 1)?;
                fields.insert(head.clone(), raw_value(rewritten)?);
            }
            format_object(fields)
        }
        Some(b'[') => {
            let mut values = parse_raw_array(value.get())?;
            let Some(index) = parse_path_index(head, values.len(), position)? else {
                return format_array(values, None);
            };
            if tail.is_empty() {
                return format_array(values, Some(&ArrayRemoval::Index(index)));
            }
            let nested = &values[index];
            let rewritten = delete_json_path(nested, tail, position + 1)?;
            values[index] = raw_value(rewritten)?;
            format_array(values, None)
        }
        _ => format_raw_json(value),
    }
}

fn parse_path_index(
    element: &str,
    length: usize,
    position: usize,
) -> Result<Option<usize>, QueryError> {
    let index = element
        .trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c'])
        .parse::<i32>()
        .map_err(|_| {
            type_input_error(
                "22P02",
                format!("path element at position {position} is not an integer: \"{element}\""),
            )
        })?;
    Ok(normalize_array_index(i64::from(index), length))
}

enum ArrayRemoval<'a> {
    Index(usize),
    Key(&'a str),
    Keys(&'a [String]),
}

fn unsupported_subtraction_operand() -> QueryError {
    CassieError::Execution("operator does not exist: json - incompatible operands".into()).into()
}

fn invalid_parameter(message: &str) -> QueryError {
    CassieError::InvalidParameterValue(message.into()).into()
}

fn type_input_error(sqlstate: &'static str, message: String) -> QueryError {
    CassieError::TypeInput(TypeInputError::new(sqlstate, message)).into()
}

fn delete_object_key(document: &str, key: &str) -> Result<String, QueryError> {
    let mut fields = parse_object(document)?.0;
    fields.remove(key);
    format_object(fields)
}

fn delete_array_strings(document: &str, key: &str) -> Result<String, QueryError> {
    format_array(parse_raw_array(document)?, Some(&ArrayRemoval::Key(key)))
}

fn format_array(
    values: Vec<Box<RawValue>>,
    removal: Option<&ArrayRemoval<'_>>,
) -> Result<String, QueryError> {
    let mut result = String::from("[");
    let mut retained = 0;
    for (index, value) in values.into_iter().enumerate() {
        if removal.is_some_and(|removal| match removal {
            ArrayRemoval::Index(remove_index) => index == *remove_index,
            ArrayRemoval::Key(key) => json_string_matches(&value, key),
            ArrayRemoval::Keys(keys) => keys.iter().any(|key| json_string_matches(&value, key)),
        }) {
            continue;
        }
        if retained > 0 {
            result.push_str(", ");
        }
        result.push_str(&format_raw_json(&value)?);
        retained += 1;
    }
    result.push(']');
    Ok(result)
}

fn json_string_matches(value: &RawValue, expected: &str) -> bool {
    serde_json::from_str::<String>(value.get()).is_ok_and(|value| value == expected)
}
