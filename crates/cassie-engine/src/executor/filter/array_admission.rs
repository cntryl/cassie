//! Source-expression scratch bounds over already evaluated native array inputs.
use super::super::EvalContext;
use super::{QueryError, Value};
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul, value_clone_bytes};
use std::mem::size_of;

pub(super) fn admit(
    name: &str,
    args: &[Value],
    context: EvalContext<'_>,
) -> Result<Option<QueryMemoryReservation>, QueryError> {
    let Some(memory) = context.memory else {
        return admit_output(name, args, context);
    };
    let known = matches!(
        name,
        "_cassie_array_value"
            | "cardinality"
            | "array_length"
            | "array_cat"
            | "array_append"
            | "array_prepend"
            | "array_fill"
            | "array_to_string"
            | "string_to_array"
            | "_cassie_subscripts"
            | "_cassie_expand_array"
            | "_cassie_catalog_vector"
            | "array_dims"
            | "array_lower"
            | "array_upper"
            | "array_position"
            | "array_positions"
            | "array_remove"
            | "_cassie_char_array_remove"
            | "array_replace"
            | "_cassie_char_array_replace"
            | "array_ndims"
            | "array_reverse"
            | "array_sort"
            | "array_shuffle"
            | "array_sample"
            | "trim_array"
    );
    if !known {
        return Ok(None);
    }
    if let Some(controls) = context.controls {
        controls.check_interruption()?;
    }
    let mut bytes = args.iter().try_fold(1024, |bytes, value| {
        add(bytes, mul(value_clone_bytes(value)?, 4)?)
    })?;
    if matches!(
        name,
        "_cassie_array_value" | "string_to_array" | "_cassie_catalog_vector"
    ) {
        if let Some(Value::String(text)) = args.first() {
            bytes = add(bytes, mul(text.len(), 128)?)?;
        }
    }
    if name == "_cassie_expand_array" {
        if let Some(Value::Array(array)) = args.first() {
            // Each element gets a row with its two columns.
            bytes = add(bytes, mul(array.elements().len(), 512)?)?;
        }
    }
    if name == "array_fill" {
        bytes = add(bytes, mul(filled_bytes(args)?, 4)?)?;
    }
    memory.grow(bytes)?;
    Ok(None)
}

/// Reserves what a call builds while it runs, for an expression that is not
/// charged for its scratch. The caller charges the finished result.
fn admit_output(
    name: &str,
    args: &[Value],
    context: EvalContext<'_>,
) -> Result<Option<QueryMemoryReservation>, QueryError> {
    let Some(controls) = super::super::execution_controls(context) else {
        return Ok(None);
    };
    let bytes = match name {
        "array_fill" => filled_bytes(args)?,
        "string_to_array" => split_bytes(args)?,
        "array_cat"
        | "array_append"
        | "array_prepend"
        | "array_remove"
        | "_cassie_char_array_remove"
        | "array_reverse"
        | "array_sort"
        | "array_shuffle"
        | "array_sample"
        | "trim_array" => args.iter().try_fold(size_of::<Value>(), |bytes, value| {
            add(bytes, value_clone_bytes(value)?)
        })?,
        _ => return Ok(None),
    };
    controls.check_interruption()?;
    Ok(Some(controls.reserve_query_memory(bytes)?))
}

/// The bytes of the elements that `array_fill` makes, or 0 for arguments that
/// it refuses.
fn filled_bytes(args: &[Value]) -> Result<usize, QueryError> {
    let [fill, Value::Array(shape), bounds @ ..] = args else {
        return Ok(0);
    };
    if shape.elements().is_empty() || bounds.iter().any(Value::is_null) {
        return Ok(0);
    }
    let count = shape.elements().iter().try_fold(1_usize, |count, length| {
        let Value::Int64(length) = length else {
            return None;
        };
        count.checked_mul(usize::try_from(*length).ok()?)
    });
    let Some(count) = count else {
        return Ok(0);
    };
    Ok(mul(
        count,
        add(size_of::<Value>(), value_clone_bytes(fill)?)?,
    )?)
}

/// The bytes of the parts that `string_to_array` makes. A part is a `String`
/// first and then an element, and a short text takes at least eight bytes.
fn split_bytes(args: &[Value]) -> Result<usize, QueryError> {
    let [Value::String(input), delimiter, ..] = args else {
        return Ok(0);
    };
    let parts = match delimiter {
        Value::Null => input.chars().count(),
        Value::String(delimiter) if !delimiter.is_empty() => {
            add(input.matches(delimiter.as_str()).count(), 1)?
        }
        _ => 1,
    };
    Ok(add(
        mul(parts, size_of::<String>() + size_of::<Value>() + 8)?,
        input.len(),
    )?)
}
