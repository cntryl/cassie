//! Engine adapter for the BYTEA codecs: query admission and cancellation
//! checks come from `Work`; the codec itself lives in `cassie-expressions`.
use super::{QueryError, Work};
use cassie_expressions::eval::bytea_codec::{self, CodecError};

/// Maps a codec failure to the engine diagnostic it has always produced.
fn into_query(error: CodecError<QueryError>) -> QueryError {
    match error {
        CodecError::Invalid(message) => {
            QueryError::Cassie(cassie_runtime::CassieError::InvalidParameterValue(message))
        }
        CodecError::Bytea(error) => QueryError::Cassie(error.into()),
        CodecError::Check(error) => error,
    }
}

pub(super) fn hex_bytes(input: &str, work: &Work<'_>) -> Result<Vec<u8>, QueryError> {
    bytea_codec::hex_bytes(input, || work.check()).map_err(into_query)
}

pub(super) fn decode(input: &str, format: &str, work: &Work<'_>) -> Result<Vec<u8>, QueryError> {
    bytea_codec::decode(input, format, || work.check()).map_err(into_query)
}

pub(super) fn encode(bytes: &[u8], format: &str, work: &Work<'_>) -> Result<String, QueryError> {
    bytea_codec::encode(bytes, format, || work.check()).map_err(into_query)
}

#[cfg(test)]
mod tests {
    use super::{decode, encode, Work};
    use crate::types::Value;
    use cassie_runtime::controls::QueryCancellationHandle;
    use cassie_runtime::controls::QueryExecutionControls;
    #[test]
    fn should_interrupt_codec_given_cancellation_after_admission_when_bytes_are_consumed() {
        // Arrange
        let cancellation = QueryCancellationHandle::new();
        let controls = QueryExecutionControls::with_cancellation(
            &crate::config::CassieRuntimeLimits::default(),
            std::time::Instant::now(),
            cancellation.clone(),
        );
        let work = Work::admit("decode", &[], Some(&controls)).unwrap();
        cancellation.cancel();
        // Act
        let result = decode("00ff", "hex", &work).map_err(cassie_runtime::CassieError::from);
        // Assert
        assert!(matches!(
            result,
            Err(cassie_runtime::CassieError::QueryCanceled)
        ));
        drop(work);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_bound_encoding_allocations_given_padding_and_line_boundaries_when_formats_encode() {
        // Arrange
        for length in [0, 1, 2, 3, 56, 57, 58] {
            let bytes = vec![255; length];
            let carrier = Value::String(format!("\\x{}", "ff".repeat(length)));
            for format in ["hex", "escape", "base64"] {
                let controls = QueryExecutionControls::from_limits(
                    &crate::config::CassieRuntimeLimits::default(),
                    std::time::Instant::now(),
                );
                let args = [carrier.clone(), Value::String(format.into())];
                let work = Work::admit("encode", &args, Some(&controls)).unwrap();
                // Act
                let encoded = encode(&bytes, format, &work).unwrap();
                // Assert
                assert!(
                    bytes.capacity() + encoded.capacity() <= controls.peak_query_memory_bytes()
                );
                if length == 57 && format == "base64" {
                    assert_eq!(encoded, format!("{}\n", "/".repeat(76)));
                }
                drop(work);
                assert_eq!(controls.current_query_memory_bytes(), 0);
            }
        }
    }

    #[test]
    fn should_bound_decoding_allocations_given_padding_and_line_boundaries_when_formats_round_trip()
    {
        // Arrange
        for length in [0, 1, 2, 3, 56, 57, 58] {
            let bytes = vec![255; length];
            let carrier = Value::String(format!("\\x{}", "ff".repeat(length)));
            for format in ["hex", "escape", "base64"] {
                let args = [carrier.clone(), Value::String(format.into())];
                let encoding_work = Work::admit("encode", &args, None).unwrap();
                let encoded = encode(&bytes, format, &encoding_work).unwrap();
                let controls = QueryExecutionControls::from_limits(
                    &crate::config::CassieRuntimeLimits::default(),
                    std::time::Instant::now(),
                );
                let args = [Value::String(encoded.clone()), Value::String(format.into())];
                let work = Work::admit("decode", &args, Some(&controls)).unwrap();
                let admitted = controls.current_query_memory_bytes();
                // Act
                let decoded = decode(&encoded, format, &work).unwrap();
                // Assert
                assert_eq!(decoded, bytes, "{format} length {length}");
                assert!(decoded.capacity() + 2 * decoded.len() + 2 <= admitted);
                drop(work);
                assert_eq!(controls.current_query_memory_bytes(), 0);
            }
        }
    }
}
