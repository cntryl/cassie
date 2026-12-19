//! Raw JSON document parsing and PostgreSQL JSONB text formatting.
use std::{collections::BTreeMap, fmt};

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;

#[derive(Debug, PartialEq, Eq)]
pub enum DocumentError {
    InvalidDocument(String),
    Numeric(String),
    InvalidValue,
}

impl std::fmt::Display for DocumentError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidDocument(message) => write!(formatter, "invalid JSON document: {message}"),
            Self::Numeric(message) => formatter.write_str(message),
            Self::InvalidValue => formatter.write_str("invalid JSON value"),
        }
    }
}

impl std::error::Error for DocumentError {}

/// Object members keyed by name, kept as unparsed raw JSON values.
pub struct RawObject(pub BTreeMap<String, Box<RawValue>>);

impl<'de> Deserialize<'de> for RawObject {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct RawObjectVisitor;

        impl<'de> Visitor<'de> for RawObjectVisitor {
            type Value = RawObject;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                let mut fields = BTreeMap::new();
                while let Some((field, value)) = map.next_entry::<String, Box<RawValue>>()? {
                    fields.insert(field, value);
                }
                Ok(RawObject(fields))
            }
        }

        deserializer.deserialize_map(RawObjectVisitor)
    }
}

/// Parses a JSON object into its raw members.
///
/// # Errors
///
/// Returns an invalid-document error when the input is not a JSON object.
pub fn parse_object(document: &str) -> Result<RawObject, DocumentError> {
    serde_json::from_str::<RawObject>(document).map_err(|error| invalid_document(&error))
}

/// Returns the raw value of one top-level object member, if present.
///
/// # Errors
///
/// Returns an invalid-document error when the input is not a valid JSON object.
pub fn object_field(
    document: &str,
    requested: &str,
) -> Result<Option<Box<RawValue>>, DocumentError> {
    struct FieldVisitor<'a>(&'a str);

    impl<'de> Visitor<'de> for FieldVisitor<'_> {
        type Value = Option<Box<RawValue>>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a JSON object")
        }

        fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
        where
            M: MapAccess<'de>,
        {
            let mut selected = None;
            while let Some((key, value)) = map.next_entry::<String, Box<RawValue>>()? {
                if key == self.0 {
                    selected = Some(value);
                }
            }
            Ok(selected)
        }
    }

    serde_json::Deserializer::from_str(document)
        .deserialize_map(FieldVisitor(requested))
        .map_err(|error| invalid_document(&error))
}

/// Parses a JSON array into its raw elements.
///
/// # Errors
///
/// Returns an invalid-document error when the input is not a JSON array.
pub fn parse_array(document: &str) -> Result<Vec<Box<RawValue>>, DocumentError> {
    serde_json::from_str::<Vec<Box<RawValue>>>(document).map_err(|error| invalid_document(&error))
}

/// Parses one JSON value as raw text.
///
/// # Errors
///
/// Returns an invalid-document error when the input is not valid JSON.
pub fn parse_value(document: &str) -> Result<Box<RawValue>, DocumentError> {
    serde_json::from_str::<Box<RawValue>>(document).map_err(|error| invalid_document(&error))
}

/// Wraps owned JSON text as a raw value.
///
/// # Errors
///
/// Returns an invalid-document error when the text is not valid JSON.
pub fn raw_value(value: String) -> Result<Box<RawValue>, DocumentError> {
    RawValue::from_string(value).map_err(|error| invalid_document(&error))
}

/// Formats raw object members in PostgreSQL JSONB key order.
///
/// # Errors
///
/// Returns an error when a member cannot be re-encoded.
pub fn format_object(fields: BTreeMap<String, Box<RawValue>>) -> Result<String, DocumentError> {
    let mut fields = fields.into_iter().collect::<Vec<_>>();
    fields.sort_unstable_by(|(left, _), (right, _)| {
        left.len()
            .cmp(&right.len())
            .then_with(|| left.as_bytes().cmp(right.as_bytes()))
    });
    let mut result = String::from("{");
    for (index, (field, value)) in fields.into_iter().enumerate() {
        if index > 0 {
            result.push_str(", ");
        }
        result.push_str(&serde_json::to_string(&field).map_err(|error| invalid_document(&error))?);
        result.push_str(": ");
        result.push_str(&format_value(&value)?);
    }
    result.push('}');
    Ok(result)
}

/// Formats raw array elements as PostgreSQL JSONB text.
///
/// # Errors
///
/// Returns an error when an element cannot be formatted.
pub fn format_array(values: Vec<Box<RawValue>>) -> Result<String, DocumentError> {
    let mut result = String::from("[");
    for (index, value) in values.into_iter().enumerate() {
        if index > 0 {
            result.push_str(", ");
        }
        result.push_str(&format_value(&value)?);
    }
    result.push(']');
    Ok(result)
}

/// Formats one raw JSON value as PostgreSQL JSONB text.
///
/// # Errors
///
/// Returns an error when the value cannot be formatted.
pub fn format_value(value: &RawValue) -> Result<String, DocumentError> {
    let token = value.get();
    match token.trim_start().as_bytes().first() {
        Some(b'{') => format_object(parse_object(token)?.0),
        Some(b'[') => format_array(parse_array(token)?),
        Some(b'"') => {
            let text =
                serde_json::from_str::<String>(token).map_err(|error| invalid_document(&error))?;
            serde_json::to_string(&text).map_err(|error| invalid_document(&error))
        }
        Some(b'-' | b'0'..=b'9') => cassie_core::types::extended::numeric::parse_text(token)
            .map(|number| number.to_string())
            .map_err(|error| DocumentError::Numeric(error.message)),
        Some(b't' | b'f' | b'n') => Ok(token.to_owned()),
        _ => Err(DocumentError::InvalidValue),
    }
}

fn invalid_document(error: &serde_json::Error) -> DocumentError {
    DocumentError::InvalidDocument(error.to_string())
}
