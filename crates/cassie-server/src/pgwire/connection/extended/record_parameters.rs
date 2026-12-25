//! `Bind` parameters typed by a named composite or composite array OID (#1268).
//!
//! User-range OIDs have no builtin codec. Text input is the record or array
//! literal itself. Binary input (`record_recv`, `array_recv`) is decoded field
//! by field and handed on as the equivalent literal, so both formats are
//! converted and validated by the one typed input path the SQL cast uses.
use super::super::codecs::{self, input_memory};
use super::text_parameters::{admit_owned_text, array_text_memory, DecodedTextParameter};
use super::{Cassie, ExtendedQueryError};
use crate::types::composite::{format_record_with, receive_record_binary, CompositeRef};
use crate::types::extended::{temporal::default_session, ExtendedType};
use crate::types::typed::TypedValue;
use crate::types::{ArrayDimension, DataType, RecordValue, SqlArray, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, mul, numeric_input_bytes};
use cassie_runtime::CassieError;
use std::mem::size_of;

#[cfg(test)]
#[path = "record_parameter_memory_tests.rs"]
mod memory_tests;

/// A parameter slot whose OID names a composite type or its array type.
#[derive(Debug, Clone)]
pub(super) struct RecordParameter {
    descriptor: CompositeRef,
    is_array: bool,
}

impl RecordParameter {
    /// The record description of `oid` in `database`, if it names a composite
    /// type or the array type of one.
    pub(super) fn for_oid(cassie: &Cassie, database: &str, oid: i32) -> Option<Self> {
        let oid = u32::try_from(oid).ok()?;
        let (metadata, is_array) = cassie
            .catalog
            .get_composite_type_by_oid(oid)
            .map(|metadata| (metadata, false))
            .or_else(|| {
                cassie
                    .catalog
                    .get_composite_type_by_array_oid(oid)
                    .map(|metadata| (metadata, true))
            })?;
        metadata
            .database
            .eq_ignore_ascii_case(database)
            .then(|| Self {
                descriptor: metadata.descriptor(),
                is_array,
            })
    }
}

fn malformed(index: usize, detail: &str) -> ExtendedQueryError {
    let error: cassie_runtime::CassieError = cassie_runtime::DiagnosticError::new(
        "22P03",
        format!(
            "incorrect binary data format in bind parameter {}",
            index + 1
        ),
    )
    .with_detail(detail.to_owned())
    .into();
    ExtendedQueryError::cassie(&error)
}

/// Named records retain their descriptor at Bind so comparisons, field reads
/// and explicit casts all see the same value. Ordinary composite arrays still
/// use the array input path when cast.
pub(super) fn decode(
    parameter: Option<&[u8]>,
    format: i16,
    record: &RecordParameter,
    index: usize,
    controls: &QueryExecutionControls,
) -> Result<DecodedTextParameter, ExtendedQueryError> {
    let Some(parameter) = parameter else {
        return Ok(DecodedTextParameter::unaccounted(Value::Null));
    };
    let typed = !record.is_array && !record.descriptor.is_anonymous()
        || crate::types::graph::GraphTypeKind::of(&record.descriptor).is_some();
    if format == 0 {
        let text = std::str::from_utf8(parameter)
            .map_err(|_| ExtendedQueryError::protocol("invalid composite bind parameter"))?;
        if !typed {
            return admit_owned_text(text, controls);
        }
        let memory = controls.reserve_query_memory(typed_input_bytes(text, record)?)?;
        return DecodedTextParameter::admitted(parse_typed(text, record, controls)?, memory);
    }
    let bytes = if record.is_array {
        binary_record_array_bytes(parameter, &record.descriptor)?
    } else {
        binary_record_bytes(parameter, &record.descriptor)?
    };
    let memory = controls.reserve_query_memory(bytes)?;
    let text = if record.is_array {
        let array = receive_array(parameter, &record.descriptor)
            .map_err(|detail| malformed(index, &detail))?;
        array_text(&array).map_err(|detail| malformed(index, &detail))?
    } else {
        let value = receive_record(parameter, &record.descriptor)
            .map_err(|detail| malformed(index, &detail))?;
        record_text(&value)
    };
    if typed {
        let mut memory = memory;
        memory.try_grow(typed_input_bytes(&text, record)?)?;
        let value = parse_typed(&text, record, controls)?;
        return DecodedTextParameter::admitted(value, memory);
    }
    DecodedTextParameter::admitted(Value::String(text), memory)
}

fn binary_record_array_bytes(
    input: &[u8],
    descriptor: &CompositeRef,
) -> Result<usize, CassieError> {
    let decoded =
        input_memory::binary_array(input, |field| binary_record_bytes(field, descriptor))?;
    // The record array renderer builds a parallel array of escaped record literals.
    mul(4, decoded)
}

fn binary_record_bytes(mut input: &[u8], descriptor: &CompositeRef) -> Result<usize, CassieError> {
    if input_memory::read_word(&mut input).and_then(|count| usize::try_from(count).ok())
        != Some(descriptor.fields.len())
    {
        return Ok(0);
    }
    let mut bytes = add(8, mul(descriptor.fields.len(), size_of::<Value>())?)?;
    for field in &descriptor.fields {
        if input_memory::read_word(&mut input).is_none() {
            break;
        }
        let Some(length) = input_memory::read_word(&mut input) else {
            break;
        };
        if length == -1 {
            continue;
        }
        let Some(length) = usize::try_from(length)
            .ok()
            .filter(|length| *length <= input.len())
        else {
            break;
        };
        let (payload, rest) = input.split_at(length);
        let data_type = field.data_type.flattened();
        let field_bytes = if let DataType::Composite(nested) = data_type {
            binary_record_bytes(payload, nested)?
        } else if let Some(element) = array_element(data_type) {
            binary_record_array_bytes(payload, element)?
        } else {
            let decoded = input_memory::binary(payload, data_type.type_oid(), false)?;
            // Scalar formatting keeps its wire value plus a text representation.
            add(64, add(decoded, mul(6, payload.len())?)?)?
        };
        // A parent record quotes or escapes its field representation, then
        // appends it to a growing output string while the child remains live.
        bytes = add(bytes, mul(4, field_bytes)?)?;
        input = rest;
    }
    Ok(bytes)
}

/// Account for field directories even inside quoted nested records, where
/// the structural separators are invisible to the array estimator.
fn typed_input_bytes(text: &str, record: &RecordParameter) -> Result<usize, CassieError> {
    let mut bytes = array_text_memory(text)?;
    if !record.is_array {
        let mut numeric = false;
        bytes = add(bytes, record_field_bytes(&record.descriptor, &mut numeric)?)?;
        if numeric {
            for field in text
                .split(['(', ')', ',', '"', '\\', '{', '}'])
                .filter(|part| !part.is_empty())
            {
                bytes = add(bytes, numeric_input_bytes(field)?)?;
            }
        }
    }
    Ok(bytes)
}

fn record_field_bytes(descriptor: &CompositeRef, numeric: &mut bool) -> Result<usize, CassieError> {
    let mut bytes = mul(
        descriptor.fields.len(),
        size_of::<Value>() + size_of::<String>(),
    )?;
    for field in &descriptor.fields {
        let mut data_type = field.data_type.flattened();
        while let DataType::Array(inner) = data_type {
            data_type = inner.flattened();
        }
        match data_type {
            DataType::Composite(nested) => {
                bytes = add(bytes, record_field_bytes(nested, numeric)?)?;
            }
            DataType::Extended(ExtendedType::Numeric(_)) => *numeric = true,
            _ => {}
        }
    }
    Ok(bytes)
}

/// Use the assignment input path for both wire formats, including the
/// additional invariants on reserved graph values.
fn parse_typed(
    text: &str,
    record: &RecordParameter,
    controls: &QueryExecutionControls,
) -> Result<Value, ExtendedQueryError> {
    let outcome = if record.is_array {
        crate::executor::scan::composite_arrays::from_text(text, &record.descriptor)
    } else {
        crate::executor::filter::assign_record(
            &Value::String(text.to_owned()),
            &record.descriptor,
            Some(controls),
        )
        .map_err(cassie_runtime::CassieError::from)
    };
    outcome.map_err(|error| ExtendedQueryError::cassie(&error))
}

/// The element descriptor of an array-of-composite field type.
fn array_element(data_type: &DataType) -> Option<&CompositeRef> {
    match data_type {
        DataType::Array(inner) => match inner.as_ref() {
            DataType::Composite(descriptor) => Some(descriptor),
            _ => None,
        },
        _ => None,
    }
}

fn receive_record(bytes: &[u8], descriptor: &CompositeRef) -> Result<RecordValue, String> {
    receive_record_binary(bytes, descriptor, |data_type, field| {
        if let DataType::Composite(nested) = data_type {
            return receive_record(field, nested)
                .map(|record| Value::Typed(TypedValue::Record(record)));
        }
        if let Some(element) = array_element(data_type) {
            return receive_array(field, element).map(Value::Array);
        }
        codecs::binary_to_value_with_vector(field, data_type.type_oid(), false)
            .map_err(|error| error.to_string())
    })
}

fn read_i32(cursor: &mut &[u8]) -> Result<i32, String> {
    let Some((head, rest)) = cursor.split_first_chunk::<4>() else {
        return Err("insufficient data left in array message".to_owned());
    };
    *cursor = rest;
    Ok(i32::from_be_bytes(*head))
}

/// `array_recv` over `record_recv` elements of `descriptor`.
fn receive_array(bytes: &[u8], descriptor: &CompositeRef) -> Result<SqlArray, String> {
    const MAX_DIMENSIONS: i32 = 6;
    let mut cursor = bytes;
    let dimension_count = read_i32(&mut cursor)?;
    if !(0..=MAX_DIMENSIONS).contains(&dimension_count) {
        return Err(format!("invalid number of dimensions: {dimension_count}"));
    }
    let _has_null = read_i32(&mut cursor)?;
    let element_oid = read_i32(&mut cursor)?;
    if u32::try_from(element_oid).ok() != Some(descriptor.oid) {
        return Err(format!(
            "wrong element type: expected {}, received {element_oid}",
            descriptor.oid
        ));
    }
    let capacity = usize::try_from(dimension_count).expect("validated dimension count");
    let mut dimensions = Vec::with_capacity(capacity);
    let mut count = usize::from(dimension_count > 0);
    for _ in 0..dimension_count {
        let length = read_i32(&mut cursor)?;
        let lower_bound = read_i32(&mut cursor)?;
        let size = usize::try_from(length).map_err(|_| "invalid array dimension".to_owned())?;
        count = count
            .checked_mul(size)
            .ok_or_else(|| "array size exceeds the maximum allowed".to_owned())?;
        dimensions.push(ArrayDimension {
            length,
            lower_bound,
        });
    }
    // Every element needs at least its four-byte length.
    if count > cursor.len() / 4 {
        return Err("insufficient data left in array message".to_owned());
    }
    let mut elements = Vec::with_capacity(count);
    for _ in 0..count {
        let length = read_i32(&mut cursor)?;
        if length == -1 {
            elements.push(Value::Null);
            continue;
        }
        let length = usize::try_from(length)
            .ok()
            .filter(|length| *length <= cursor.len())
            .ok_or_else(|| "insufficient data left in array message".to_owned())?;
        let (element, rest) = cursor.split_at(length);
        cursor = rest;
        elements.push(Value::Typed(TypedValue::Record(receive_record(
            element, descriptor,
        )?)));
    }
    if !cursor.is_empty() {
        return Err("improper binary format in array message".to_owned());
    }
    SqlArray::new(dimensions, elements)
}

fn array_text(array: &SqlArray) -> Result<String, String> {
    let rendered = retext(array)?;
    crate::types::array_value::format_text_in(&rendered, &DataType::Text, default_session())
        .ok_or_else(|| "composite array cannot be rendered as text".to_owned())
}

/// `array` with each record replaced by its literal text, so the array
/// formatter quotes every element exactly once.
fn retext(array: &SqlArray) -> Result<SqlArray, String> {
    let elements = array
        .elements()
        .iter()
        .map(|element| match element {
            Value::Typed(TypedValue::Record(record)) => Value::String(record_text(record)),
            other => other.clone(),
        })
        .collect();
    SqlArray::new(array.dimensions().to_vec(), elements)
}

/// The record literal of a decoded record, each field rendered by the wire
/// text codec of its own type.
fn record_text(record: &RecordValue) -> String {
    format_record_with(record, &mut |value, data_type| match (value, data_type) {
        (Value::Typed(TypedValue::Record(nested)), _) => record_text(nested),
        (Value::Array(array), field_type) if array_element(field_type).is_some() => {
            array_text(array).unwrap_or_default()
        }
        _ => codecs::value_to_text(value, data_type.type_oid()),
    })
}
