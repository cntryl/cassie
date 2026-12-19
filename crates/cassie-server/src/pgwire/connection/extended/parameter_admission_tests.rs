//! Private Parse resource mapping also covers the admitted semantic-error frame.

use std::time::Instant;

use super::{decode_parameter, ExtendedQueryError};
use crate::config::CassieRuntimeLimits;
use crate::sql::{ParameterAdmissionError, ParameterSemanticDiagnostic};
use crate::types::Value;
use cassie_runtime::controls::QueryExecutionControls;

#[test]
fn should_preserve_parse_out_of_memory_when_semantic_error_admission_is_denied() {
    // Arrange
    let controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: 1,
            query_timeout_ms: 0,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    );
    let ample = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: 65_536,
            query_timeout_ms: 0,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    );
    let diagnostic = ParameterSemanticDiagnostic::Indeterminate { slot: 0 };

    // Act
    let error = ExtendedQueryError::parameter_admission(
        ParameterAdmissionError::Semantic(diagnostic),
        &controls,
    );
    let admitted = ExtendedQueryError::parameter_admission(
        ParameterAdmissionError::Semantic(diagnostic),
        &ample,
    );
    let retained = ample.current_query_memory_bytes();
    let semantic_fields_match = admitted.pg_error.code == "42P08"
        && admitted.pg_error.message == "could not determine data type of parameter $1"
        && admitted.pg_error.detail.is_none();
    let admitted_frame_present = admitted
        .pg_error
        .encoded_semantic_frame()
        .is_some_and(|frame| {
            frame.first() == Some(&b'E') && frame.windows(7).any(|field| field == b"C42P08\0")
        });
    let admitted_protocol_error = admitted.record_protocol_error;
    drop(admitted);
    let released = ample.current_query_memory_bytes();

    // Assert
    assert_eq!(error.pg_error.code, "53200");
    assert!(!error.record_protocol_error);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert!(controls.peak_query_memory_bytes() <= 1);
    assert!(semantic_fields_match);
    assert!(admitted_frame_present);
    assert!(!admitted_protocol_error);
    assert!(retained > 0);
    assert_eq!(released, 0);
}

#[test]
fn should_decode_binary_json_bind_formats_as_ordinary_objects() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let text = br#"{"$serde_json::private::Number":"ordinary","nested":{"$serde_json::private::RawValue":"[1,]"}}"#;
    let mut binary_jsonb = vec![1];
    binary_jsonb.extend_from_slice(text);
    let mut nested = serde_json::Map::new();
    nested.insert(
        "$serde_json::private::RawValue".into(),
        serde_json::Value::String("[1,]".into()),
    );
    let mut expected = serde_json::Map::new();
    expected.insert(
        "$serde_json::private::Number".into(),
        serde_json::Value::String("ordinary".into()),
    );
    expected.insert("nested".into(), serde_json::Value::Object(nested));
    let expected = serde_json::Value::Object(expected);

    // Act
    let json = decode_parameter(Some(text), 1, 114, 0, &controls).expect("binary JSON bind");
    let jsonb =
        decode_parameter(Some(&binary_jsonb), 1, 3802, 1, &controls).expect("binary JSONB bind");
    let retained = controls.current_query_memory_bytes();
    let values_match = matches!(&json.value, Value::Json(value) if value == &expected)
        && matches!(&jsonb.value, Value::Json(value) if value == &expected)
        && json.memory.is_some()
        && jsonb.memory.is_some();
    drop((json, jsonb));

    // Assert
    assert!(values_match);
    assert!(retained > 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_validate_jsonb_bind_at_plain_decode_peak_without_rendering_decimal_text() {
    // Arrange
    let text = b"1e+8192";
    let mut binary = vec![1];
    binary.extend_from_slice(text);
    let invalid = br#"{"a-long":"\u0000","z":1e+131072}"#;
    let ample =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let parsed = crate::runtime::accounted::json_arena::parse_value(text, &ample)
        .expect("borrowed number carrier");
    let parse_peak = ample.peak_query_memory_bytes();
    drop(parsed);

    for (format, raw) in [(0, text.as_slice()), (1, binary.as_slice())] {
        let budget = raw.len() + parse_peak;
        let controls = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: budget,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        );
        let admission = controls
            .reserve_query_memory(raw.len())
            .expect("raw Bind input");

        // Act
        let result = decode_parameter(Some(raw), format, 3802, 0, &controls);

        // Assert
        assert!(budget < 8193, "canonical decimal output would not fit");
        let result = result.expect("JSONB validation needs only the decoded carrier");
        assert!(matches!(&result.value, Value::Json(value)
            if value.as_number().is_some_and(|number| number.as_str() == "1e+8192")));
        drop(result);
        drop(admission);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    let invalid = decode_parameter(Some(invalid), 0, 3802, 0, &ample);
    assert!(matches!(invalid, Err(error) if error.pg_error.code == "22003"));
}

#[test]
fn should_admit_binary_numeric_scale_alignment_without_masking_invalid_input() {
    // Arrange
    let mut numeric = [0_u8, 1, 0xff, 0xb0, 0, 0, 0, 0, 0, 1];
    let alignment_digits = 4 * 80;
    let workspace = 32 + 4 * (4 + alignment_digits);

    for allowance in [workspace - 1, workspace] {
        let controls = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: numeric.len() + allowance,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        );
        let admission = controls
            .reserve_query_memory(numeric.len())
            .expect("raw Bind input");

        // Act
        let result = decode_parameter(Some(&numeric), 1, 1700, 0, &controls);

        // Assert
        if allowance == workspace {
            let result = result.expect("receive NUMERIC after admitting the divisor");
            assert_eq!(
                result.value,
                Value::Typed(crate::types::typed::TypedValue::Numeric(
                    crate::types::extended::numeric::Numeric::zero(),
                )),
            );
        } else {
            assert!(matches!(result, Err(error) if error.pg_error.code == "54000"));
        }
        drop(admission);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    numeric[8..].copy_from_slice(&10_000_u16.to_be_bytes());
    let controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: numeric.len(),
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    );
    let admission = controls
        .reserve_query_memory(numeric.len())
        .expect("raw Bind input");
    let result = decode_parameter(Some(&numeric), 1, 1700, 0, &controls);
    assert!(matches!(result, Err(error) if error.pg_error.code == "22P03"));
    drop(admission);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_decode_single_bit_with_one_owned_byte_given_text_and_binary_input() {
    // Arrange
    let text = b"1";
    let binary = [0, 0, 0, 1, 0xff];
    for (raw, format) in [(text.as_slice(), 0), (binary.as_slice(), 1)] {
        for oid in [1560, 1562] {
            let controls = QueryExecutionControls::from_limits(
                &CassieRuntimeLimits {
                    query_memory_budget_bytes: raw.len() + 1,
                    ..CassieRuntimeLimits::default()
                },
                Instant::now(),
            );
            let admission = controls
                .reserve_query_memory(raw.len())
                .expect("raw Bind input");

            // Act
            let result = decode_parameter(Some(raw), format, oid, 0, &controls)
                .expect("one packed byte fits");

            // Assert
            let Value::Typed(value) = &result.value else {
                panic!("typed bit string");
            };
            assert_eq!(value.text(), "1");
            assert_eq!(controls.current_query_memory_bytes(), raw.len() + 1);
            drop(result);
            drop(admission);
            assert_eq!(controls.current_query_memory_bytes(), 0);
        }
    }
}
