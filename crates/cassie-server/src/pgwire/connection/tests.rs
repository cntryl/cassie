use super::*;
use crate::types::{DataType, Value};
use cassie_runtime::ColumnMeta;
use cassie_runtime::QueryResult;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::AsyncWrite;

#[test]
fn should_release_startup_packet_storage_when_the_session_is_ready() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        for password in ["", "test password"] {
            let config = CassieRuntimeConfig {
                password: password.to_owned(),
                ..CassieRuntimeConfig::default()
            };
            let cassie = Arc::new(Cassie::new_in_memory_with_config(config).expect("Cassie"));
            cassie.startup().expect("startup");
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind startup listener");
            let mut client = TcpStream::connect(listener.local_addr().expect("startup address"))
                .await
                .expect("connect startup client");
            let (socket, peer) = listener.accept().await.expect("accept startup client");
            let mut packet = (PROTOCOL_MAJOR_3 << 16).to_be_bytes().to_vec();
            packet.extend_from_slice(
                b"user\0root\0database\0postgres\0application_name\0startup-fixture\0fixture_client_tag\0opaque-metadata\0\0",
            );
            client
                .write_u32(u32::try_from(packet.len() + 4).expect("startup length"))
                .await
                .expect("send startup length");
            client.write_all(&packet).await.expect("send startup packet");
            let transport = PgwireTransport::negotiate(socket, None)
                .await
                .expect("read startup transport");
            let (read_half, _) = split(TimedWriteTransport::new(transport, Duration::from_secs(5)));
            let mut reader = BufReader::new(read_half);
            let mut state = SessionState::for_runtime(cassie.runtime());
            let mut response = Vec::new();

            // Act
            let mut step = handle_startup(
                Arc::clone(&cassie),
                cassie.runtime(),
                &mut reader,
                &mut response,
                &mut state,
                None,
            )
            .await;
            if !password.is_empty() {
                let ConnectionStep::Continue(HandshakeState::AwaitPassword { user, database }) =
                    step
                else {
                    panic!("startup did not challenge for a password");
                };
                assert_eq!(response, b"R\0\0\0\x08\0\0\0\x03");
                assert_eq!(
                    state.startup_parameters.get("fixture_client_tag").map(String::as_str),
                    Some("opaque-metadata")
                );
                response.clear();
                client.write_u8(PASSWORD_MESSAGE_TAG).await.expect("password tag");
                client
                    .write_u32(u32::try_from(password.len() + 5).expect("password length"))
                    .await
                    .expect("send password length");
                client.write_all(password.as_bytes()).await.expect("send password");
                client.write_u8(0).await.expect("password terminator");
                step = handle_password(
                    Arc::clone(&cassie),
                    cassie.runtime(),
                    &mut reader,
                    &mut response,
                    &mut state,
                    PasswordAuthContext {
                        user,
                        database,
                        peer_ip: peer.ip(),
                        iam: None,
                    },
                    std::future::pending(),
                )
                .await;
            }

            // Assert
            assert!(matches!(step, ConnectionStep::Continue(HandshakeState::Ready)));
            assert!(response.starts_with(b"R\0\0\0\x08\0\0\0\0"));
            assert!(response.ends_with(b"Z\0\0\0\x05I"));
            let session = state.session.as_ref().expect("authenticated session");
            assert_eq!(session.user, "root");
            assert_eq!(session.current_database(), Some("postgres"));
            assert_eq!(session.setting("application_name").expect("setting"), "startup-fixture");
            assert!(state.startup_user.is_none());
            assert!(state.startup_database.is_none());
            assert_eq!(state.startup_parameters.capacity(), 0);
        }
    });
}

#[test]
fn should_leave_authentication_tokens_untouched_when_password_workers_are_full() {
    // Arrange
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut config = CassieRuntimeConfig {
                password: "test password".to_string(),
                auth_user_attempts_per_minute: 1,
                auth_ip_attempts_per_minute: 1,
                ..CassieRuntimeConfig::default()
            };
            config.limits.max_password_auth_workers = 1;
            let cassie = Arc::new(Cassie::new_in_memory_with_config(config).unwrap());
            cassie.startup().unwrap();
            let permit = cassie.runtime().try_begin_password_auth().unwrap();
            let context = || PasswordAuthContext {
                user: "root".to_string(),
                database: None,
                peer_ip: std::net::Ipv4Addr::LOCALHOST.into(),
                iam: None,
            };
            let authenticate = |cassie| authenticate_startup_credential(
                cassie, context(), "wrong".to_string(), std::future::pending(),
            );

            // Act
            let full = authenticate(Arc::clone(&cassie)).await;
            drop(permit);
            let invalid = authenticate(Arc::clone(&cassie)).await;
            let throttled = authenticate(cassie).await;

            // Assert
            assert!(matches!(full, Err(CassieError::Execution(message)) if message == "password authentication capacity exhausted"));
            assert!(matches!(invalid, Err(CassieError::Unauthorized)));
            assert!(matches!(throttled, Err(CassieError::AuthenticationRateLimited)));
        });
}

#[test]
fn should_encode_internal_char_zero_with_identity_codes() {
    // Arrange
    let values = ["", "a", "d", "too long"];

    // Act
    let encoded =
        values.map(|value| super::codecs::value_to_binary(&Value::String(value.into()), 18));

    // Assert
    assert_eq!(encoded[0].as_ref().expect("zero char").as_slice(), &[0]);
    assert_eq!(encoded[1].as_ref().expect("always").as_slice(), b"a");
    assert_eq!(encoded[2].as_ref().expect("by default").as_slice(), b"d");
    assert!(encoded[3].is_err());
}

#[derive(Default)]
struct CountingWrite {
    bytes: Vec<u8>,
    flushes: usize,
}

impl AsyncWrite for CountingWrite {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.bytes.extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.flushes += 1;
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[test]
fn should_leave_pgwire_simple_query_result_for_the_ready_for_query_flush() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );
    let mut builder = QueryResult::try_builder(&controls).expect("result builder");
    builder
        .try_push_column(&ColumnMeta::from_data_type("id", &DataType::Text))
        .expect("column");
    builder
        .try_push_row(&[Value::String("doc-1".to_string())])
        .expect("first row");
    builder
        .try_push_row(&[Value::String("doc-2".to_string())])
        .expect("second row");
    builder.try_set_command("SELECT").expect("command");
    let result = builder.finish().expect("result");

    runtime.block_on(async {
        let mut writer = CountingWrite::default();

        // Act
        write_simple_query_result(&mut writer, result)
            .await
            .expect("write simple query result");

        // Assert
        assert_eq!(writer.flushes, 0);
        assert_eq!(writer.bytes[0], b'T');
        assert!(writer.bytes.contains(&b'D'));
        assert!(writer.bytes.contains(&b'C'));
    });
}

#[test]
fn should_reject_binary_float8_for_integer_beyond_exact_range() {
    // Arrange
    let inexact = Value::Int64(9_007_199_254_740_993);
    let exact = Value::Int64(-9_007_199_254_740_992);

    // Act
    let inexact_result = super::codecs::value_to_binary(&inexact, 701);
    let exact_result = super::codecs::value_to_binary(&exact, 701);

    // Assert
    let error = inexact_result.expect_err("inexact int8 must not be rounded to float8");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        exact_result.expect("exact int8 encodes as float8"),
        (-9_007_199_254_740_992.0_f64).to_be_bytes().to_vec()
    );
}

#[test]
fn should_reject_binary_float8_for_i64_max() {
    // Arrange
    let saturating = Value::Int64(i64::MAX);
    let minimum = Value::Int64(i64::MIN);

    // Act
    let saturating_result = super::codecs::value_to_binary(&saturating, 701);
    let minimum_result = super::codecs::value_to_binary(&minimum, 701);

    // Assert
    let error = saturating_result.expect_err("i64::MAX has no exact float8 representation");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        minimum_result.expect("i64::MIN is an exact power of two"),
        (-9_223_372_036_854_775_808.0_f64).to_be_bytes().to_vec()
    );
}

#[test]
fn should_preserve_json_string_documents_in_binary_array_elements() {
    // Arrange
    let value = Value::Json(serde_json::json!(["hi"]));
    let expected = [
        0, 0, 0, 1, // One SQL array dimension.
        0, 0, 0, 0, // No SQL NULL element.
        0, 0, 0, 114, // Existing JSON element OID.
        0, 0, 0, 1, // One element.
        0, 0, 0, 1, // Lower bound one.
        0, 0, 0, 4, // JSON document byte length, including quotes.
        b'"', b'h', b'i', b'"',
    ];

    // Act
    let encoded = super::codecs::value_to_binary(&value, 34_114);
    let decoded = super::codecs::binary_to_value(&expected, 34_114);

    // Assert
    assert_eq!(encoded.expect("encode JSON string array element"), expected);
    assert_eq!(
        decoded.expect("decode JSON string array element"),
        Value::Array(
            crate::types::SqlArray::from_elements(vec![Value::Json(serde_json::json!("hi"))])
                .expect("one-dimensional JSON array")
        )
    );
}

#[test]
fn should_preserve_nested_json_documents_in_binary_array_elements() {
    // Arrange
    let value = Value::Json(serde_json::json!([[1, 2]]));
    let expected = [
        0, 0, 0, 1, // One SQL array dimension, containing one JSON document.
        0, 0, 0, 0, // No SQL NULL element.
        0, 0, 0, 114, // Existing JSON element OID.
        0, 0, 0, 1, // One element.
        0, 0, 0, 1, // Lower bound one.
        0, 0, 0, 5, // JSON document byte length.
        b'[', b'1', b',', b'2', b']',
    ];

    // Act
    let encoded = super::codecs::value_to_binary(&value, 34_114);
    let decoded = super::codecs::binary_to_value(&expected, 34_114);

    // Assert
    assert_eq!(
        encoded.expect("encode nested JSON array document"),
        expected
    );
    assert_eq!(
        decoded.expect("decode nested JSON array document"),
        Value::Array(
            crate::types::SqlArray::from_elements(vec![Value::Json(serde_json::json!([1, 2]))])
                .expect("one-dimensional array with nested JSON document")
        )
    );
}
#[test]
fn should_encode_declared_vectors_from_json_returning_arrays() {
    // Arrange
    let values = [
        Value::Json(serde_json::json!([1.5, -2.0])),
        Value::Json(serde_json::json!([
            f64::from(f32::MAX),
            f64::from(f32::MIN)
        ])),
    ];
    let expected = [
        vec![0, 2, 0, 0, 63, 192, 0, 0, 192, 0, 0, 0],
        vec![0, 2, 0, 0, 127, 127, 255, 255, 255, 127, 255, 255],
    ];

    // Act
    let results = values
        .map(|value| super::codecs::value_to_binary_with_typmod_and_vector(&value, 0, 2, true));

    // Assert
    for (result, expected) in results.into_iter().zip(expected) {
        assert_eq!(result.expect("declared vector RETURNING carrier"), expected);
    }
}

#[test]
fn should_reject_invalid_json_returning_vector_components() {
    // Arrange
    let values = [
        Value::Json(serde_json::json!([])),
        Value::Json(serde_json::json!([1.0])),
        Value::Json(serde_json::json!([1.0, 2.0, 3.0])),
        Value::Json(serde_json::json!([null, 2.0])),
        Value::Json(serde_json::json!(["1", 2.0])),
        Value::Json(serde_json::json!([true, 2.0])),
        Value::Json(serde_json::json!([[1], 2.0])),
        Value::Json(serde_json::json!([f64::MAX, 2.0])),
        Value::String("[1.0]".to_string()),
    ];

    // Act
    let results = values
        .map(|value| super::codecs::value_to_binary_with_typmod_and_vector(&value, 0, 2, true));

    // Assert
    for result in results {
        assert_eq!(
            result
                .expect_err("invalid declared vector representation")
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
}
#[test]
fn should_roundtrip_maximum_supported_binary_vector_width() {
    // Arrange
    let vector = crate::types::Vector::new(vec![0.25; 16_000]);
    let expected = Value::Vector(vector.clone());
    let expected_header = [62, 128, 0, 0];

    // Act
    let bytes =
        super::codecs::value_to_binary_with_typmod_and_vector(&Value::Vector(vector), 0, -1, true)
            .expect("maximum supported vector width");
    let decoded = super::codecs::binary_to_value_with_vector(&bytes, 0, true)
        .expect("decode maximum supported vector width");

    // Assert
    assert_eq!(bytes.len(), 64_004);
    assert_eq!(bytes[..4], expected_header);
    assert!(bytes[4..]
        .as_chunks::<4>()
        .0
        .iter()
        .all(|component| *component == [62, 128, 0, 0]));
    assert_eq!(decoded, expected);
}

#[test]
fn should_encode_declared_vectors_from_text_parameter_strings() {
    // Arrange
    let cases = [
        ("[1.5,-2.0]", vec![0, 2, 0, 0, 63, 192, 0, 0, 192, 0, 0, 0]),
        (
            " [ 1.5 , -2 ] ",
            vec![0, 2, 0, 0, 63, 192, 0, 0, 192, 0, 0, 0],
        ),
        (
            "[3.4028234663852886e38,-3.4028234663852886e38]",
            vec![0, 2, 0, 0, 127, 127, 255, 255, 255, 127, 255, 255],
        ),
        (
            "[0.1,-0.0]",
            vec![0, 2, 0, 0, 61, 204, 204, 205, 128, 0, 0, 0],
        ),
    ];

    // Act
    let results = cases.map(|(text, expected)| {
        (
            text,
            super::codecs::value_to_binary_with_typmod_and_vector(
                &Value::String(text.to_string()),
                0,
                2,
                true,
            ),
            expected,
        )
    });

    // Assert
    for (text, result, expected) in results {
        assert_eq!(
            result.unwrap_or_else(|error| panic!("declared vector {text}: {error}")),
            expected,
            "declared vector {text}"
        );
    }
}

#[test]
fn should_reject_invalid_declared_vector_text_parameter_strings() {
    // Arrange
    let values = [
        "null",
        "[]",
        "[1]",
        "[1,2,3]",
        "[null,2]",
        "[\"1\",2]",
        "[true,2]",
        "[[1],2]",
        "[3.4028236e38,2]",
        "[NaN,2]",
        "[1,2] trailing",
    ];

    // Act
    let results = values.map(|text| {
        super::codecs::value_to_binary_with_typmod_and_vector(
            &Value::String(text.to_string()),
            0,
            2,
            true,
        )
    });

    // Assert
    for result in results {
        assert_eq!(
            result.expect_err("invalid declared vector text").kind(),
            io::ErrorKind::InvalidData
        );
    }
}

// Focused mechanism probe: parse borrowed fixed-array tokens with the same
// RawValue deserializer used by the production vector SeqAccess visitor.
#[test]
fn should_borrow_vector_numeric_tokens_from_the_original_text() {
    // Arrange
    let text = "[3.4028234663852886e38,-3.4028234663852886e38]";
    let expected = ["3.4028234663852886e38", "-3.4028234663852886e38"];
    let offsets = [1, 2 + expected[0].len()];

    // Act
    let tokens = serde_json::from_str::<[&serde_json::value::RawValue; 2]>(text)
        .expect("borrowed numeric JSON tokens");
    let encoded = super::codecs::value_to_binary_with_typmod_and_vector(
        &Value::String(text.to_string()),
        0,
        2,
        true,
    );

    // Assert
    for ((token, expected), offset) in tokens.into_iter().zip(expected).zip(offsets) {
        assert_eq!(token.get(), expected);
        assert!(std::ptr::eq(
            token.get().as_ptr(),
            text.as_ptr().wrapping_add(offset)
        ));
    }
    assert_eq!(
        encoded.expect("strict finite VECTOR boundary"),
        [0, 2, 0, 0, 127, 127, 255, 255, 255, 127, 255, 255]
    );
}

#[test]
fn should_reject_oversized_vector_text_sequences_before_returning_output() {
    // Arrange
    let long_sequence = format!("[1,2,{}]", "3,".repeat(16_384).trim_end_matches(','));
    let inputs = [
        long_sequence,
        "[1,2,{\"nested\":[true,null]}]".to_string(),
        "[1,2] trailing".to_string(),
        "[1,{\"not_a_number\":2}]".to_string(),
    ];

    // Act
    let outputs = inputs.map(|text| {
        super::codecs::value_to_binary_with_typmod_and_vector(&Value::String(text), 0, 2, true)
    });

    // Assert
    for output in outputs {
        assert_eq!(
            output
                .expect_err("invalid vector sequence has no encoded output")
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
}

fn record_column() -> ColumnMeta {
    let descriptor =
        crate::types::CompositeRef::new(crate::types::composite::CompositeType::anonymous(vec![
            DataType::Text,
        ]));
    ColumnMeta::from_data_type("r", &DataType::Composite(descriptor))
}

#[test]
fn should_reject_binary_results_for_a_user_range_oid_without_the_record_flag() {
    // Arrange
    let mut column = ColumnMeta::text("extension_value");
    column.type_oid = 20_000;

    // Act
    let outcome = super::codecs::validate_result_formats(&[column], &[1]);

    // Assert
    assert!(outcome.is_err());
}

#[test]
fn should_accept_binary_results_for_a_record_column() {
    // Arrange
    let column = record_column();

    // Act
    let outcome = super::codecs::validate_result_formats(&[column], &[1]);

    // Assert
    assert!(outcome.is_ok());
}

#[test]
fn should_accept_binary_results_for_the_anonymous_record_oid() {
    // Arrange
    let column = record_column();

    // Act
    let anonymous_oid = column.type_oid;

    // Assert
    assert_eq!(anonymous_oid, 2249);
}

#[test]
fn should_flag_only_record_columns_in_result_metadata() {
    // Arrange
    let text = ColumnMeta::text("t");

    // Act
    let flags = (text.is_record, record_column().is_record);

    // Assert
    assert_eq!(flags, (false, true));
}
