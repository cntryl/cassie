use std::{hint::black_box, time::Instant};

use cassie_bench_support::stress::CassieStressRunner;
use cassie_runtime::{
    accounted::{
        compact_json, json,
        json_arena::{
            jsonb_array_output::{self, OutputError},
            parse_jsonb_field, parse_value, JsonbFieldError, ValueParseError,
        },
    },
    controls::{QueryCancellationHandle, QueryExecutionControls},
    CassieError,
};
use serde_json::Value;

use super::{batch, common};

const CELLS: usize = 8;
const REFUSED_DOCUMENT: &str = r#"{"name":"small","values":[1,2,3]}"#;

fn refuse(input: &&str, controls: &QueryExecutionControls, check: bool) {
    for _ in 0..CELLS {
        let outcome = parse_value(input.as_bytes(), controls);
        assert!(matches!(
            black_box(outcome),
            Err(ValueParseError::Controlled(CassieError::ResourceLimit(_)))
        ));
        if check {
            assert_eq!(
                controls.peak_query_memory_bytes(),
                json::serialized_decode_bytes(input.len()).expect("initial decoded-value lease")
            );
            assert_eq!(controls.current_query_memory_bytes(), 0);
        }
    }
}

fn request_cancel(value: &Value, controls: &QueryExecutionControls, check: bool) {
    for _ in 0..CELLS {
        let cancel = QueryCancellationHandle::new();
        let request = QueryExecutionControls::with_memory(
            common::settings(None),
            Instant::now(),
            cancel.clone(),
            controls.request_memory().clone(),
        );
        let mut scans = 0;
        let output = compact_json::serialize_observing(value, &request, |progress| {
            if matches!(progress, compact_json::Progress::Scan) {
                scans += 1;
                cancel.cancel();
            }
        });
        assert!(matches!(black_box(output), Err(CassieError::QueryCanceled)));
        if check {
            assert_eq!(scans, 1);
            assert!(controls.peak_query_memory_bytes() > 0);
            assert_eq!(controls.current_query_memory_bytes(), 0);
        }
    }
}

enum Invalid {
    Json(&'static [u8]),
    Jsonb(&'static [u8], &'static str),
    Array(Vec<u8>, &'static str),
}

fn invalid_inputs() -> [Invalid; CELLS] {
    let mut null_element = Vec::new();
    for header in [1_i32, 0, 3802, 1, 1, 5] {
        null_element.extend_from_slice(&header.to_be_bytes());
    }
    null_element.extend_from_slice(b"\x01null");
    [
        Invalid::Json(b"[1,]"),
        Invalid::Json(b"{bad\xff}"),
        Invalid::Array(vec![0; 12], "invalid binary array value"),
        Invalid::Array(
            null_element,
            "binary format is not supported for array OID 37802",
        ),
        Invalid::Jsonb(&[2, 255], "unsupported jsonb version number 2"),
        Invalid::Jsonb(&[1, 255], "invalid byte sequence for encoding UTF8"),
        Invalid::Jsonb(b"\x011e+131072", "value overflows numeric format"),
        Invalid::Jsonb(
            b"\x01\"\\u0000\"",
            "unsupported Unicode escape sequence: \\u0000",
        ),
    ]
}

fn reject(inputs: &[Invalid; CELLS], controls: &QueryExecutionControls, check: bool) {
    for input in inputs {
        match input {
            Invalid::Json(raw) => {
                let outcome = parse_value(raw, controls);
                assert!(matches!(black_box(outcome), Err(ValueParseError::Invalid)));
            }
            Invalid::Jsonb(..) | Invalid::Array(..) => {
                let (detail, expected) = match input {
                    Invalid::Jsonb(raw, expected) => {
                        let Err(JsonbFieldError::Diagnostic(detail)) =
                            parse_jsonb_field(raw, 2, controls)
                        else {
                            panic!("expected rejected field with a diagnostic");
                        };
                        (detail, *expected)
                    }
                    Invalid::Array(raw, expected) => {
                        let Err(OutputError::Diagnostic(detail)) =
                            jsonb_array_output::render(raw, 2, controls)
                        else {
                            panic!("expected rejected array with a diagnostic");
                        };
                        (detail, *expected)
                    }
                    Invalid::Json(_) => unreachable!("binary fixture"),
                };
                if check {
                    assert_eq!(
                        detail.as_str(),
                        format!("COPY binary field 2 is invalid: {expected}")
                    );
                    assert!(controls.current_query_memory_bytes() >= detail.as_str().len());
                }
                black_box(&detail);
            }
        }
        if check {
            assert_eq!(controls.current_query_memory_bytes(), 0);
        }
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    batch(
        runner,
        "runtime_json_refuse",
        CELLS,
        Some(json::serialized_decode_bytes(REFUSED_DOCUMENT.len()).expect("fixture decode size")),
        || REFUSED_DOCUMENT,
        refuse,
    );
    batch(
        runner,
        "runtime_json_cancel",
        CELLS,
        None,
        || Value::String("界".repeat(1024)),
        request_cancel,
    );
    batch(
        runner,
        "runtime_json_invalid",
        CELLS,
        None,
        invalid_inputs,
        reject,
    );
}
