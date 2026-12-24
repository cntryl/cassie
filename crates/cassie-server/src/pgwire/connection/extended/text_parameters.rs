//! Text-format (format code 0) bind parameter decoding.
//!
//! A bind parameter must decode to the same `Value` whether the client sent
//! it in text or binary format, so every declared OID with a binary codec
//! canonicalizes its text form here the way `binary_to_value` does, and
//! accepts exactly the spellings the PostgreSQL input function accepts.

use super::ExtendedQueryError;
use crate::types::builtin::{builtin_for_oid, BuiltinKind};
use crate::types::extended::ExtendedType;
use crate::types::typed::TypedValue;
use crate::types::{DataType, ObjectIdKind, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul, numeric_input_bytes, value_clone_bytes};
use std::mem::size_of;

// Text-only historical numeric adapters; their complete types/codecs remain staged.
const OID_FLOAT4: i32 = 700;
const OID_NUMERIC: i32 = 1700;
const OID_JSON: i32 = 114;
const OID_JSONB: i32 = 3802;

#[cfg(test)]
#[path = "text_parameters_tests.rs"]
mod tests;

pub(super) struct DecodedTextParameter {
    pub(super) value: Value,
    pub(super) memory: Option<QueryMemoryReservation>,
}

impl DecodedTextParameter {
    pub(super) fn unaccounted(value: Value) -> Self {
        Self {
            value,
            memory: None,
        }
    }

    pub(super) fn admitted(
        value: Value,
        mut memory: QueryMemoryReservation,
    ) -> Result<Self, ExtendedQueryError> {
        let retained = retained_parameter_bytes(&value)?;
        if retained > memory.bytes() {
            return Err(cassie_runtime::CassieError::ResourceLimit(
                "parameter decoder exceeded its admitted capacity".into(),
            )
            .into());
        }
        memory.shrink_to(retained);
        Ok(Self {
            value,
            memory: Some(memory),
        })
    }
}

fn retained_parameter_bytes(value: &Value) -> Result<usize, cassie_runtime::CassieError> {
    let (slots, values) = match value {
        Value::Array(array) => {
            let (dimensions, elements) = array.backing_capacities();
            let slots = add(
                mul(dimensions, size_of::<crate::types::ArrayDimension>())?,
                mul(elements, size_of::<Value>())?,
            )?;
            (slots, array.elements())
        }
        Value::Typed(TypedValue::Record(record)) => (
            mul(record.field_capacity(), size_of::<Value>())?,
            record.fields(),
        ),
        _ => return value_clone_bytes(value),
    };
    values.iter().try_fold(slots, |total, element| {
        add(total, retained_parameter_bytes(element)?)
    })
}

/// Temporal text parameters decode natively, in the session that binds them.
/// Without a session, text that needs one is retained after the parser
/// releases its scratch.
fn temporal_parameter(
    text: &str,
    kind: ExtendedType,
    controls: &QueryExecutionControls,
) -> Result<DecodedTextParameter, ExtendedQueryError> {
    match crate::types::extended::temporal_parameter_from_text_with_controls(kind, text, controls) {
        Ok(Some(Ok(value))) => Ok(DecodedTextParameter::unaccounted(Value::Typed(value))),
        Ok(Some(Err(error))) => Err(ExtendedQueryError::cassie(
            &cassie_runtime::CassieError::TypeInput(error),
        )),
        Ok(None) => admit_owned_text(text, controls),
        Err(error) => Err(ExtendedQueryError::cassie(&error)),
    }
}

pub(super) fn decode_text_parameter(
    parameter: &[u8],
    oid: i32,
    controls: &QueryExecutionControls,
) -> Result<DecodedTextParameter, ExtendedQueryError> {
    let text = encoding::decode(parameter)?;
    if matches!(oid, OID_JSON | OID_JSONB) {
        return decode_json_text_parameter(text, oid, controls);
    }
    let kind = u32::try_from(oid)
        .ok()
        .and_then(builtin_for_oid)
        .map(|metadata| metadata.kind);
    let bytes = match kind {
        Some(BuiltinKind::Name) => text.len().min(63),
        Some(BuiltinKind::Uuid) => 36,
        Some(BuiltinKind::Bytea) => bytea_memory(text)?,
        Some(BuiltinKind::JsonPath) => {
            cassie_runtime::accounted::json::serialized_decode_bytes(text.len())?
        }
        Some(BuiltinKind::Extended(ExtendedType::Bit { .. } | ExtendedType::VarBit { .. })) => {
            crate::types::extended::bit_string::text_capacity(text)
        }
        Some(BuiltinKind::Extended(ExtendedType::Numeric(_))) => numeric_input_bytes(text)?,
        _ => 0,
    };
    let memory = controls.reserve_query_memory(bytes)?;
    let value = match kind {
        Some(BuiltinKind::Bool) => parse_bool(text).map(Value::Bool),
        Some(BuiltinKind::Int2) => parse_integer(text, crate::types::IntegerWidth::I16),
        Some(BuiltinKind::Int4) => parse_integer(text, crate::types::IntegerWidth::I32),
        Some(BuiltinKind::Int8) => parse_integer(text, crate::types::IntegerWidth::I64),
        Some(BuiltinKind::Float8) => parse_float(text).map(Value::Float64),
        Some(BuiltinKind::ObjectId(kind)) if takes_number(kind, text) => parse_object_id(text),
        Some(BuiltinKind::Name) => Ok(Value::String(crate::types::name::parse_text(text))),
        Some(BuiltinKind::Extended(
            kind @ (ExtendedType::TimeTz { .. }
            | ExtendedType::TimestampTz { .. }
            | ExtendedType::Interval { .. }),
        )) => return temporal_parameter(text, kind, controls),
        Some(BuiltinKind::Extended(kind)) if kind.binds_parameters() => {
            kind.parse_text(text).map(Value::Typed).map_err(|error| {
                ExtendedQueryError::cassie(&cassie_runtime::CassieError::TypeInput(error))
            })
        }
        _ if oid == OID_NUMERIC => parse_numeric(text),
        _ if oid == OID_FLOAT4 => parse_float(text).map(Value::Float64),
        Some(BuiltinKind::JsonPath) => sql_json_path::JsonPath::new(text)
            .map(|path| Value::String(path.to_string()))
            .map_err(|error| {
                ExtendedQueryError::cassie(&cassie_runtime::CassieError::Parse(error.to_string()))
            }),
        Some(BuiltinKind::Date) => return temporal_parameter(text, ExtendedType::Date, controls),
        Some(BuiltinKind::Time) => {
            return temporal_parameter(text, ExtendedType::Time { precision: None }, controls);
        }
        Some(BuiltinKind::Timestamp) => {
            return temporal_parameter(text, ExtendedType::Timestamp { precision: None }, controls);
        }
        Some(BuiltinKind::Uuid) => crate::types::uuid_text::parse(text)
            .map(|uuid| Value::String(uuid.to_string()))
            .ok_or_else(|| ExtendedQueryError::invalid_input_syntax("uuid", text)),
        Some(BuiltinKind::Bytea) => crate::types::bytea_input::canonical(text)
            .map(Value::String)
            .map_err(|error| ExtendedQueryError::cassie(&error.into())),
        _ => return decode_array_or_text(text, oid, controls),
    }?;
    DecodedTextParameter::admitted(value, memory)
}

fn bytea_memory(text: &str) -> Result<usize, ExtendedQueryError> {
    use crate::types::bytea_input::{scan_escape, scan_hex, ByteaInputError};

    let mut decoded = 0;
    let mut emit = |_| decoded += 1;
    let check = || Ok::<_, ByteaInputError>(());
    let scanned = if let Some(digits) = text.strip_prefix("\\x") {
        scan_hex(digits, check, &mut emit)
    } else {
        scan_escape(text, check, &mut emit)
    };
    scanned.map_err(|error| ExtendedQueryError::cassie(&error.into()))?;
    Ok(add(2, mul(2, decoded)?)?)
}

fn decode_json_text_parameter(
    text: &str,
    oid: i32,
    controls: &QueryExecutionControls,
) -> Result<DecodedTextParameter, ExtendedQueryError> {
    let parsed = match cassie_runtime::accounted::json_arena::parse_value(text.as_bytes(), controls)
    {
        Ok(parsed) => parsed,
        Err(cassie_runtime::accounted::json_arena::ValueParseError::Controlled(error)) => {
            return Err(ExtendedQueryError::cassie(&error));
        }
        Err(cassie_runtime::accounted::json_arena::ValueParseError::Invalid) if oid == OID_JSON => {
            return Err(ExtendedQueryError::invalid_input_syntax("json", text));
        }
        Err(cassie_runtime::accounted::json_arena::ValueParseError::Invalid) => {
            return Err(match crate::types::jsonb::canonical(text) {
                Err(error) => {
                    ExtendedQueryError::cassie(&cassie_runtime::CassieError::TypeInput(error))
                }
                Ok(_) => ExtendedQueryError::protocol("invalid JSONB bind parameter"),
            });
        }
    };
    if oid == OID_JSONB {
        crate::types::jsonb::validate(parsed.get()).map_err(|error| {
            ExtendedQueryError::cassie(&cassie_runtime::CassieError::TypeInput(error))
        })?;
    }
    let (value, memory) = parsed.into_parts();
    Ok(DecodedTextParameter {
        value: Value::Json(value),
        memory: Some(memory),
    })
}

pub(super) fn admit_owned_text(
    text: &str,
    controls: &QueryExecutionControls,
) -> Result<DecodedTextParameter, ExtendedQueryError> {
    let memory = controls.reserve_query_memory(text.len())?;
    Ok(DecodedTextParameter {
        value: Value::String(text.to_owned()),
        memory: Some(memory),
    })
}

fn decode_array_or_text(
    text: &str,
    oid: i32,
    controls: &QueryExecutionControls,
) -> Result<DecodedTextParameter, ExtendedQueryError> {
    match crate::sql::binder::parameter_data_type_for_oid(oid) {
        Some(DataType::Array(element_type)) => {
            let mut bytes = array_text_memory(text)?;
            match element_type.as_ref() {
                DataType::Json | DataType::Jsonb => {
                    bytes = add(
                        bytes,
                        mul(
                            3,
                            cassie_runtime::accounted::json::serialized_decode_bytes(text.len())?,
                        )?,
                    )?;
                }
                DataType::Extended(ExtendedType::Numeric(_)) => {
                    for element in text
                        .split([',', '{', '}', '[', ']', '"'])
                        .filter(|part| !part.is_empty())
                    {
                        bytes = add(bytes, numeric_input_bytes(element)?)?;
                    }
                }
                _ => {}
            }
            let memory = controls.reserve_query_memory(bytes)?;
            let in_session = array_in_session(text, &element_type, controls);
            let (text, unreadable) = match &in_session {
                Ok(Some(stored)) => (stored.as_str(), None),
                Ok(None) => (text, None),
                Err(error) => (text, Some(error)),
            };
            crate::types::array::parse_text_array_with_dimensions(text, &element_type)
                .map_err(|error| match error {
                    crate::types::array::TextArrayError::Invalid(detail) => {
                        malformed_array(text, &detail)
                    }
                    crate::types::array::TextArrayError::TypeInput(error) => {
                        ExtendedQueryError::cassie(&cassie_runtime::CassieError::TypeInput(error))
                    }
                    crate::types::array::TextArrayError::UnsupportedJsonDocumentNull => {
                        ExtendedQueryError::unsupported(error.to_string())
                    }
                })
                .and_then(|mut parsed| {
                    if let Some(error) = unreadable {
                        return Err(ExtendedQueryError::cassie(error));
                    }
                    let json_elements =
                        matches!(element_type.as_ref(), DataType::Json | DataType::Jsonb);
                    // Bracket-form JSON array parameters use JSON null
                    // slots as SQL NULLs. PostgreSQL brace-form array
                    // input keeps a quoted JSON document null distinct.
                    if json_elements && text.trim_start().starts_with('[') {
                        for element in &mut parsed.flat_elements {
                            if matches!(
                                element,
                                crate::types::array::ParsedTextArrayElement::Value(value)
                                    if value.is_null()
                            ) {
                                *element = crate::types::array::ParsedTextArrayElement::SqlNull;
                            }
                        }
                    }
                    if json_elements
                        && parsed.flat_elements.iter().any(|element| {
                            matches!(
                                element,
                                crate::types::array::ParsedTextArrayElement::Value(value)
                                    if value.is_null()
                            )
                        })
                    {
                        return Err(ExtendedQueryError::unsupported(
                            crate::types::array::TextArrayError::UnsupportedJsonDocumentNull
                                .to_string(),
                        ));
                    }
                    parsed
                        .into_sql_array(&element_type)
                        .map(Value::Array)
                        .map_err(|_| ExtendedQueryError::protocol("invalid text array parameter"))
                })
                .and_then(|value| DecodedTextParameter::admitted(value, memory))
        }
        _ => admit_owned_text(text, controls),
    }
}

pub(super) fn array_text_memory(text: &str) -> Result<usize, cassie_runtime::CassieError> {
    // The array parser keeps its flat elements, the nested JSON value and a
    // flat JSON copy. SQL carrier conversion builds its own element directory.
    let mut structural = 1;
    let mut quoted = false;
    let mut escaped = false;
    for byte in text.bytes() {
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            quoted = !quoted;
        } else if !quoted && matches!(byte, b',' | b'{' | b'[' | b':' | b'(') {
            structural += 1;
        }
    }
    add(
        mul(
            3,
            cassie_runtime::accounted::json::serialized_decode_bytes(structural)?,
        )?,
        mul(8, text.len())?,
    )
}

/// An array of dates or times with its elements as the binding session reads
/// them. `None` for other arrays and for text that is not an array.
fn array_in_session(
    text: &str,
    element_type: &DataType,
    controls: &QueryExecutionControls,
) -> Result<Option<String>, cassie_runtime::CassieError> {
    if !crate::types::session_text::is_read_by_session(element_type) {
        return Ok(None);
    }
    let Some(session) = controls.temporal_session() else {
        return Ok(None);
    };
    let data_type = DataType::Array(Box::new(element_type.clone()));
    crate::types::session_text::text_in_session(text, &data_type, &session)
}

/// Array text that does not parse is invalid input (`22P02`), never a
/// protocol violation. Element-level errors keep their own message.
fn malformed_array(text: &str, detail: &str) -> ExtendedQueryError {
    let message = if detail.starts_with("invalid ") {
        detail.to_string()
    } else {
        format!("malformed array literal: \"{text}\"")
    };
    ExtendedQueryError::cassie(&cassie_runtime::CassieError::TypeInput(
        crate::types::extended::TypeInputError::new("22P02", message),
    ))
}

/// Accepts the spellings PostgreSQL's `boolin` accepts: any unique prefix of
/// `true`/`false`/`yes`/`no`, `on`/`off`, and `1`/`0`, case-insensitively and
/// with surrounding whitespace ignored.
pub(super) fn parse_bool(text: &str) -> Result<bool, ExtendedQueryError> {
    crate::types::boolean::parse_text(text)
        .ok_or_else(|| ExtendedQueryError::invalid_input_syntax("boolean", text))
}

fn parse_integer(
    text: &str,
    width: crate::types::IntegerWidth,
) -> Result<Value, ExtendedQueryError> {
    use crate::types::integer::{self, IntegerInputError};
    let name = match width {
        crate::types::IntegerWidth::I16 => "smallint",
        crate::types::IntegerWidth::I32 => "integer",
        crate::types::IntegerWidth::I64 => "bigint",
    };
    integer::parse(text, width)
        .map(Value::Int64)
        .map_err(|error| match error {
            IntegerInputError::Syntax => ExtendedQueryError::invalid_input_syntax(name, text),
            IntegerInputError::Range => ExtendedQueryError::numeric_value_out_of_range(name, text),
        })
}

/// `oid` input is a number, and so is a `reg*` value written in digits. A `reg*` name is left
/// to its cast, which has the catalog.
fn takes_number(kind: ObjectIdKind, text: &str) -> bool {
    !kind.is_alias() || !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn parse_object_id(text: &str) -> Result<Value, ExtendedQueryError> {
    crate::types::object_id::parse_oid_text(text)
        .map(|oid| Value::Int64(i64::from(oid)))
        .map_err(|error| ExtendedQueryError::cassie(&error.into()))
}

fn parse_float(text: &str) -> Result<f64, ExtendedQueryError> {
    crate::types::float_input::parse(text).map_err(|error| match error {
        crate::types::FloatInputError::Syntax => {
            ExtendedQueryError::invalid_input_syntax("double precision", text)
        }
        crate::types::FloatInputError::Range => {
            ExtendedQueryError::numeric_value_out_of_range("double precision", text)
        }
    })
}

/// NUMERIC has no exact storage type, so integral text keeps full `i64`
/// precision and any other valid number decodes as a float.
fn parse_numeric(text: &str) -> Result<Value, ExtendedQueryError> {
    let text = text.trim();
    if let Ok(value) = text.parse::<i64>() {
        return Ok(Value::Int64(value));
    }
    text.parse::<f64>()
        .map(Value::Float64)
        .map_err(|_| ExtendedQueryError::invalid_input_syntax("numeric", text))
}

#[path = "text_encoding.rs"]
mod encoding;
