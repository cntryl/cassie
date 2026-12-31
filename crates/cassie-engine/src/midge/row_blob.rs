use cassie_runtime::CassieError;
#[cfg(any(test, feature = "transport-test-hooks"))]
pub(crate) use cassie_storage::row_blob::expected_type_tag;
#[cfg(any(test, feature = "transport-test-hooks"))]
use cassie_storage::row_blob::{field_bit, Cursor, RowFieldMeta, FORMAT_VERSION, MAGIC, TYPE_JSON};
pub(crate) use cassie_storage::row_blob::{RowBlobEncodeError, RowSchema};

mod compact;
mod vector_field;

pub(crate) use compact::encode_compact_value;
pub(crate) use vector_field::VectorColumn;

pub(crate) fn encode_row(
    schema: &RowSchema,
    payload: &serde_json::Value,
) -> Result<Vec<u8>, CassieError> {
    cassie_storage::row_blob::encode_row(schema, payload).map_err(|error| match error {
        RowBlobEncodeError::Layout(error) => CassieError::from(error),
        RowBlobEncodeError::FieldValue(error) => map_row_value_error(error),
    })
}

fn map_row_value_error(error: cassie_storage::row_blob::RowBlobValueError) -> CassieError {
    match error {
        cassie_storage::row_blob::RowBlobValueError::InvalidValue(message) => {
            CassieError::InvalidVector(message)
        }
        cassie_storage::row_blob::RowBlobValueError::InvalidEncoding(message) => {
            CassieError::Parse(message)
        }
        cassie_storage::row_blob::RowBlobValueError::Unsupported(message) => {
            CassieError::Unsupported(message)
        }
        cassie_storage::row_blob::RowBlobValueError::TypeInput { sqlstate, message } => {
            CassieError::from(cassie_runtime::DiagnosticError::new(sqlstate, message))
        }
    }
}

pub(crate) fn decode_row(schema: &RowSchema, row: &[u8]) -> Result<serde_json::Value, CassieError> {
    cassie_storage::row_blob::decode_row(schema, row, decode_engine_json)
        .map_err(map_row_decode_error)
}

pub(crate) fn decode_engine_json(bytes: &[u8]) -> Result<serde_json::Value, CassieError> {
    let controls = crate::midge::adapter::PublicationControlScope::current_query_controls();
    match cassie_runtime::accounted::json_arena::parse_value_with_optional_controls(
        bytes,
        controls.as_ref(),
    ) {
        // The copy drops the spare capacity that the parser left in its arrays.
        Ok(parsed) => Ok(parsed.get().clone()),
        Err(cassie_runtime::accounted::json_arena::ValueParseError::Controlled(error)) => {
            Err(error)
        }
        Err(cassie_runtime::accounted::json_arena::ValueParseError::Invalid) => {
            let detail = cassie_runtime::accounted::json_arena::syntax_error(bytes);
            Err(CassieError::Parse(format!(
                "invalid JSON in row blob: {detail}"
            )))
        }
    }
}

fn map_row_decode_error(
    error: cassie_storage::row_blob::RowBlobDecodeError<CassieError>,
) -> CassieError {
    match error {
        cassie_storage::row_blob::RowBlobDecodeError::Codec(error) => error.into(),
        cassie_storage::row_blob::RowBlobDecodeError::Json(error) => error,
        cassie_storage::row_blob::RowBlobDecodeError::DataCorruption { sqlstate, message } => {
            CassieError::from(cassie_runtime::DiagnosticError::new(sqlstate, message))
        }
    }
}

pub(crate) fn canonical_bytea_text(value: &str) -> Result<String, CassieError> {
    cassie_storage::row_blob::canonical_bytea_text(value).map_err(map_row_value_error)
}

#[cfg(any(test, feature = "transport-test-hooks"))]
#[path = "row_blob/test_fixtures.rs"]
pub(super) mod test_fixtures;

#[cfg(test)]
mod engine_json_tests {
    use super::decode_engine_json;
    use cassie_runtime::accounted::json::retained_bytes;

    /// Refs #2098. A parser grows an array in steps. A decoded row value keeps
    /// no spare capacity, because a query is charged for all it holds.
    #[test]
    fn should_keep_no_spare_array_capacity_in_a_decoded_row_value() {
        // Arrange
        let documents: [&[u8]; 3] = [
            b"[1,2,3,4,5]",
            b"[[1],[2],[3]]",
            br#"{"k":1,"a":[[0],[1]]}"#,
        ];

        // Act
        let charges = documents.map(|document| {
            let value = decode_engine_json(document).expect("stored JSON");
            let exact = value.clone();
            (
                retained_bytes(&value).expect("charge"),
                retained_bytes(&exact).expect("exact charge"),
            )
        });

        // Assert
        for (charged, exact) in charges {
            assert_eq!(charged, exact);
        }
    }
}
