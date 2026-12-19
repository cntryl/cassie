use std::hint::black_box;

use cassie_bench_support::stress::CassieStressRunner;
use cassie_core::types::jsonb_format;
use cassie_runtime::{
    accounted::json_arena::{binary_json_text, jsonb_array_output, parse_jsonb_field},
    controls::QueryExecutionControls,
};
use serde_json::Value;

use super::{batch, document_batches::DOCUMENTS, SCALES};

struct Field {
    json: &'static [u8],
    jsonb: Vec<u8>,
    text: String,
    canonical: String,
}

fn fields(rows: usize) -> Vec<Field> {
    DOCUMENTS
        .into_iter()
        .cycle()
        .take(rows)
        .map(|raw| {
            let value: Value = serde_json::from_str(raw).expect("ordinary input oracle");
            let mut jsonb = vec![1];
            jsonb.extend_from_slice(raw.as_bytes());
            Field {
                json: raw.as_bytes(),
                jsonb,
                text: value.to_string(),
                canonical: jsonb_format::format(&value).expect("canonical input oracle"),
            }
        })
        .collect()
}

fn copy_json(fields: &[Field], controls: &QueryExecutionControls, check: bool) {
    for field in fields {
        let output = binary_json_text(black_box(field.json), controls).expect("JSON field");
        if check {
            assert_eq!(output.as_str(), field.text);
            assert!(controls.current_query_memory_bytes() >= output.as_str().len());
        }
        black_box(&output);
    }
}

fn copy_jsonb(fields: &[Field], controls: &QueryExecutionControls, check: bool) {
    for (index, field) in fields.iter().enumerate() {
        let output = parse_jsonb_field(black_box(&field.jsonb), index + 1, controls)
            .expect("JSONB version and field");
        if check {
            assert_eq!(output.as_str(), field.canonical);
            assert!(controls.current_query_memory_bytes() >= output.as_str().len());
        }
        black_box(&output);
    }
}

struct ArrayField {
    bytes: Vec<u8>,
    expected: String,
}

fn field_array(rows: usize, compact: bool) -> ArrayField {
    let outer = i32::try_from(rows / 4).expect("fixture dimension");
    let lower = if compact { i32::MAX - outer + 1 } else { 0 };
    // Two dimensions, SQL NULL flag, JSONB element OID, then lengths and bounds.
    let mut bytes = Vec::new();
    for header in [2_i32, 1, 3802, outer, lower, 4, 1] {
        bytes.extend_from_slice(&header.to_be_bytes());
    }
    for _ in 0..outer {
        for body in [b"10".as_slice(), "\"é\"".as_bytes(), b"true", b""] {
            if body.is_empty() {
                bytes.extend_from_slice(&(-1_i32).to_be_bytes());
            } else {
                let length = i32::try_from(body.len() + 1).expect("fixture field length");
                bytes.extend_from_slice(&length.to_be_bytes());
                bytes.push(1);
                bytes.extend_from_slice(body);
            }
        }
    }
    let outer_len = usize::try_from(outer).expect("positive fixture dimension");
    let expected = if compact {
        // lower + length overflows, although lower + (length - 1) is valid.
        format!("[{}]", vec![r#"[10,"é",true,null]"#; outer_len].join(","))
    } else {
        let values = vec![r#"{10,"\"é\"",true,NULL}"#; outer_len].join(",");
        format!("[0:{}][1:4]={{{values}}}", outer - 1)
    };
    ArrayField { bytes, expected }
}

fn copy_array(field: &ArrayField, controls: &QueryExecutionControls, check: bool) {
    let output = jsonb_array_output::render(black_box(&field.bytes), 1, controls)
        .expect("binary JSONB array rendering");
    if check {
        assert_eq!(output.as_str(), field.expected);
        assert!(controls.current_query_memory_bytes() >= field.expected.len());
    }
    black_box(&output);
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    for scale in SCALES {
        batch(
            runner,
            "runtime_json_binary_copy",
            scale,
            None,
            || fields(scale),
            |input, controls, check| copy_json(input, controls, check),
        );
        batch(
            runner,
            "runtime_jsonb_binary_copy",
            scale,
            None,
            || fields(scale),
            |input, controls, check| copy_jsonb(input, controls, check),
        );
        batch(
            runner,
            "runtime_jsonb_array_copy",
            scale,
            None,
            || field_array(scale, false),
            copy_array,
        );
        batch(
            runner,
            "runtime_jsonb_array_compact",
            scale,
            None,
            || field_array(scale, true),
            copy_array,
        );
    }
}
