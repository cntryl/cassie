use crate::types::Value;

/// Keep JSON-only scalar documents that the existing primitive carriers cannot preserve.
/// Ordinary signed/floating numeric and Boolean JSON scalar semantics stay unchanged.
#[must_use]
pub fn requires_document_carrier(value: &serde_json::Value) -> bool {
    value.is_null()
        || value.is_string()
        || value
            .as_u64()
            .is_some_and(|number| i64::try_from(number).is_err())
}

/// The key of the stored form of a `json` text that its document does not tell.
const TEXT_KEY: &str = "$cassie_json_v1";

/// Accepts exactly the bytes it was made with.
struct Expected<'a>(&'a [u8]);

impl std::io::Write for Expected<'_> {
    fn write(&mut self, written: &[u8]) -> std::io::Result<usize> {
        self.0 = self
            .0
            .strip_prefix(written)
            .ok_or_else(|| std::io::Error::other("another text"))?;
        Ok(written.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn is_written_as(document: &serde_json::Value, text: &str) -> bool {
    let mut expected = Expected(text.as_bytes());
    serde_json::to_writer(&mut expected, document).is_ok() && expected.0.is_empty()
}

fn has_text_key(document: &serde_json::Value) -> bool {
    document
        .as_object()
        .is_some_and(|object| object.contains_key(TEXT_KEY))
}

/// The stored form of the `json` text that was read as `document`.
///
/// It is the document itself where that is written as `text`. A text with other
/// spacing, key order or repeated keys is kept beside its key, so a stored
/// string is always a string document.
#[must_use]
pub fn stored_text(text: &str, document: &serde_json::Value) -> serde_json::Value {
    if !has_text_key(document) && is_written_as(document, text) {
        return document.clone();
    }
    let mut stored = serde_json::Map::new();
    stored.insert(TEXT_KEY.to_owned(), text.into());
    serde_json::Value::Object(stored)
}

/// The value of a `json` column that is stored as `stored`.
#[must_use]
pub fn read_stored(stored: &serde_json::Value) -> Value {
    match stored.get(TEXT_KEY) {
        Some(serde_json::Value::String(text)) => Value::String(text.clone()),
        _ => Value::Json(stored.clone()),
    }
}

/// The document of a `json` column that is stored as `stored`.
#[must_use]
pub fn stored_document(stored: serde_json::Value) -> serde_json::Value {
    match read_stored(&stored) {
        Value::String(text) => serde_json::from_str(&text).unwrap_or(stored),
        _ => stored,
    }
}

#[doc(hidden)]
pub const NON_FINITE_JSON_NUMBER: &str =
    "non-finite floating-point values cannot be represented in JSON";

/// Converts a runtime value to its JSON representation.
///
/// # Errors
/// Returns an error for a non-finite float or vector component.
pub fn try_value_to_json(value: Value) -> Result<serde_json::Value, &'static str> {
    match value {
        Value::Null => Ok(serde_json::Value::Null),
        Value::Bool(value) => Ok(serde_json::Value::Bool(value)),
        Value::Int64(value) => Ok(serde_json::Value::Number(value.into())),
        Value::Float64(value) => serde_json::Number::from_f64(value)
            .map(serde_json::Value::Number)
            .ok_or(NON_FINITE_JSON_NUMBER),
        Value::String(value) => Ok(serde_json::Value::String(value)),
        Value::Vector(value) => {
            // Fallible iterator collection loses the exact size hint and can grow beyond
            // the component count reserved by controlled query output.
            let mut values = Vec::with_capacity(value.values.len());
            for component in value.values {
                let number = serde_json::Number::from_f64(f64::from(component))
                    .ok_or(NON_FINITE_JSON_NUMBER)?;
                values.push(serde_json::Value::Number(number));
            }
            Ok(serde_json::Value::Array(values))
        }
        Value::Json(value) => Ok(value),
        Value::Array(value) => Ok(value.to_nested_json()),
        Value::Typed(value) => Ok(value.to_json()),
    }
}

#[cfg(test)]
mod tests {
    use super::{read_stored, stored_text, try_value_to_json};
    use crate::types::{Value, Vector};

    #[test]
    fn should_bound_json_vector_storage_by_the_reserved_component_count() {
        // Arrange
        let dimensions = [1, 3, 8193];

        // Act
        let arrays = dimensions.map(|count| {
            let converted = try_value_to_json(Value::Vector(Vector::new(vec![1.0; count])))
                .expect("finite vector");
            let serde_json::Value::Array(values) = converted else {
                panic!("vector must produce a JSON array");
            };
            values
        });

        // Assert
        for (values, count) in arrays.iter().zip(dimensions) {
            assert_eq!(values.len(), count);
            assert!(
                values.capacity() <= count,
                "spare capacity exceeds the query reservation"
            );
        }
    }

    #[test]
    fn should_return_every_json_text_as_it_was_stored() {
        // Arrange
        let texts = [
            "1",
            "1.0",
            "\"1\"",
            "\"{}\"",
            "null",
            "{\"a\":1}",
            "{\"a\": 1}",
            "{\"b\":1,\"a\":2}",
            "{\"a\":1,\"a\":2}",
            " [1, 2]",
            "{\"$cassie_json_v1\":\"1\"}",
        ];

        // Act
        let read = texts.map(|text| {
            let document = serde_json::from_str(text).expect("JSON text");
            match read_stored(&stored_text(text, &document)) {
                Value::String(text) => text,
                Value::Json(document) => document.to_string(),
                other => panic!("a JSON column returned {other:?}"),
            }
        });

        // Assert
        assert_eq!(read, texts);
    }

    #[test]
    fn should_reject_nonfinite_float_values() {
        // Arrange
        let values = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];

        // Act
        let results = values.map(|value| try_value_to_json(Value::Float64(value)));

        // Assert
        assert!(results.iter().all(Result::is_err));
    }

    #[test]
    fn should_reject_nonfinite_vector_components_from_json_arrays() {
        // Arrange
        let value = Value::Vector(Vector::new(vec![1.0, f32::INFINITY]));

        // Act
        let result = try_value_to_json(value);

        // Assert
        assert!(result.is_err());
    }
}
