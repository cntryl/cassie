use serde_json::Value as JsonValue;

use cassie_core::types::DataType;

use super::ByteaCanonicalizer;

pub(super) fn parse_json_numeric_array(
    input: &str,
    data_type: &DataType,
    canonical_bytea: ByteaCanonicalizer,
) -> Result<JsonValue, String> {
    // Borrow original tokens after complete JSON grammar validation, so the
    // document decoder cannot round FLOAT or reclassify lexical integer -0.
    let tokens: Vec<&serde_json::value::RawValue> =
        serde_json::from_str(input).map_err(|error| format!("invalid JSON array: {error}"))?;
    tokens
        .into_iter()
        .map(|token| {
            if token.get() == "null" {
                return Ok(JsonValue::Null);
            }
            let value = match data_type {
                DataType::Float => serde_json::Number::from_f64(
                    cassie_core::types::float_input::parse(token.get())
                        .map_err(|error| error.to_string())?,
                )
                .map(JsonValue::Number)
                .ok_or_else(|| "float array element expects a finite f64 number".to_string())?,
                DataType::SmallInt | DataType::Int | DataType::BigInt => token
                    .get()
                    .parse::<i64>()
                    .map(JsonValue::from)
                    .map_err(|_| "integer array element expects an exact i64 token".to_string())?,
                _ => return Err("numeric array element family required".to_string()),
            };
            normalize_element(value, data_type, canonical_bytea)
        })
        .collect::<Result<Vec<_>, _>>()
        .map(JsonValue::Array)
}

pub(super) fn parse_json_document(input: &str) -> Result<JsonValue, String> {
    let parsed = cassie_runtime::accounted::json_arena::parse_value_with_optional_controls(
        input.as_bytes(),
        None,
    )
    .map_err(|error| match error {
        cassie_runtime::accounted::json_arena::ValueParseError::Invalid => {
            format!(
                "invalid JSON document: {}",
                cassie_runtime::accounted::json_arena::syntax_error(input.as_bytes())
            )
        }
        cassie_runtime::accounted::json_arena::ValueParseError::Controlled(error) => {
            error.to_string()
        }
    })?;
    Ok(parsed.get().clone())
}

pub(super) fn normalize_element(
    value: JsonValue,
    data_type: &DataType,
    canonical_bytea: ByteaCanonicalizer,
) -> Result<JsonValue, String> {
    if value.is_null() {
        return Ok(value);
    }
    match data_type {
        DataType::SmallInt => normalize_integer(&value, i64::from(i16::MIN), i64::from(i16::MAX)),
        DataType::Int => normalize_integer(&value, i64::from(i32::MIN), i64::from(i32::MAX)),
        DataType::BigInt => normalize_integer(&value, i64::MIN, i64::MAX),
        DataType::ObjectId(_) => normalize_integer(&value, 0, cassie_core::types::object_id::MAX_OID),
        DataType::Extended(kind) => kind
            .from_json(&value)
            .map(|typed| typed.to_json())
            .map_err(|error| error.to_string()),
        DataType::Boolean => value
            .as_bool()
            .map(JsonValue::Bool)
            .ok_or_else(|| "boolean array element expects bool".to_string()),
        DataType::Float if cassie_core::types::array_value::non_finite_float(&value).is_some() => {
            Ok(value)
        }
        DataType::Float => value
            .as_f64()
            .and_then(serde_json::Number::from_f64)
            .map(JsonValue::Number)
            .ok_or_else(|| "float array element expects a finite f64 number".to_string()),
        DataType::Name
        | DataType::Text
        | DataType::Char { .. }
        | DataType::Varchar { .. }
        | DataType::Uuid
        | DataType::Bytea
        | DataType::Date
        | DataType::Time
        | DataType::Timestamp => {
            let JsonValue::String(text) = value else {
                return Err("string-backed array element expects string".to_string());
            };
            normalize_string(text, data_type, canonical_bytea).map(JsonValue::String)
        }
        // These are document/storage families, not the selected scalar-array
        // wire family matrix. Keep their existing element policy.
        DataType::Json
        | DataType::Jsonb
        | DataType::JsonPath
        | DataType::Vector(_)
        | DataType::Array(_)
        | DataType::Null => Ok(value),
        DataType::Enum(descriptor) => enum_element(descriptor, &value),
        // A record element is either its stored document or text that the
        // executor's composite cast still has to convert field by field.
        DataType::Composite(_) => match value {
            JsonValue::String(_) | JsonValue::Object(_) => Ok(value),
            _ => Err("composite array element expects a record".to_string()),
        },
        DataType::Domain(_) => Err("arrays of domain types are not supported".to_string()),
    }
}

fn normalize_string(
    text: String,
    data_type: &DataType,
    canonical_bytea: ByteaCanonicalizer,
) -> Result<String, String> {
    match data_type {
        DataType::Name => Ok(cassie_core::types::name::parse_text(&text)),
        DataType::Char { length: Some(_) } | DataType::Varchar { length: Some(_) } => {
            character_input(&text, data_type)
                .expect("character input")
                .map_err(|error| error.to_string())
        }
        DataType::Uuid => cassie_core::types::uuid_text::parse(&text)
            .map(|uuid| uuid.to_string())
            .ok_or_else(|| "invalid UUID array element".to_string()),
        DataType::Bytea => {
            canonical_bytea(&text)
        }
        DataType::Date | DataType::Time | DataType::Timestamp => {
            use cassie_core::types::extended::ExtendedType;
            let kind = match data_type {
                DataType::Date => ExtendedType::Date,
                DataType::Time => ExtendedType::Time { precision: None },
                _ => ExtendedType::Timestamp { precision: None },
            };
            let value = kind
                .parse_text(text.trim())
                .map_err(|error| error.to_string())?;
            Ok(
                cassie_core::types::extended::temporal_legacy_text(&value)
                    .unwrap_or_else(|| value.text()),
            )
        }
        _ => Ok(text),
    }
}

pub(super) fn character_input(
    text: &str,
    data_type: &DataType,
) -> Option<Result<String, cassie_core::types::extended::TypeInputError>> {
    let (width, padded) = match data_type {
        DataType::Char { length } => (*length, true),
        DataType::Varchar { length } => (*length, false),
        _ => return None,
    };
    Some(
        cassie_core::types::char_text::conversion_plan(text, width, padded, false).map(|plan| {
            let text = &text[..plan.prefix_bytes];
            // This parser also feeds the existing canonical stored CHAR carrier.
            // Query casts materialize padding only after their own admission.
            if padded && width.is_some() {
                cassie_core::types::char_text::canonical_char_text(text).to_owned()
            } else {
                text.to_owned()
            }
        }),
    )
}

fn normalize_integer(value: &JsonValue, minimum: i64, maximum: i64) -> Result<JsonValue, String> {
    value
        .as_i64()
        .filter(|number| (minimum..=maximum).contains(number))
        .map(JsonValue::from)
        .ok_or_else(|| "integer array element is outside its declared domain".to_string())
}

/// Normalizes one enum array element to the stored scalar form
/// `{"$cassie_enum_v1": member_id}`. Label text goes through `enum_in`; a
/// stored document must name a member of `descriptor`.
pub(crate) fn enum_element(
    descriptor: &cassie_core::types::EnumType,
    value: &JsonValue,
) -> Result<JsonValue, String> {
    use cassie_core::types::{EnumRef, EnumValue};

    if let Some(member_id) = EnumValue::storage_member_id(value) {
        return descriptor
            .member(member_id)
            .map(|_| value.clone())
            .ok_or_else(|| format!("unknown member id {member_id} for enum {}", descriptor.name));
    }
    let JsonValue::String(label) = value else {
        return Err(format!(
            "enum array element expects a label of {}",
            descriptor.name
        ));
    };
    EnumValue::parse_label(&EnumRef::new(descriptor.clone()), label)
        .map(|parsed| parsed.to_storage_json())
        .map_err(|error| error.message())
}
