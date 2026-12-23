use std::{
    cmp::Ordering,
    hash::{DefaultHasher, Hash, Hasher},
};

use cassie_core::types::{
    array_value, composite,
    extended::temporal::default_session,
    jsonb_format,
    jsonb_key::{self, Number, Token},
    lanes::{LaneValidity, RawLanes},
    semantic::{compare_values, SemanticValue},
    ArrayDimension, DataType, RecordValue, SqlArray, TypeInputError, Value, Vector,
};
use serde_json::json;

use super::{kernel, text, CassieStressRunner, HEAVY, SHORT, TYPICAL};

pub(super) fn run(runner: &mut CassieStressRunner) {
    documents(runner);
    arrays(runner);
    records(runner);
    semantics(runner);
    lanes(runner);
}

fn document() -> serde_json::Value {
    json!({"long": ["x\ny", null, {"z": 12}], "a": true})
}

fn number(text: &str) -> Result<Number, TypeInputError> {
    Number::from_validated(text, || Ok(()))
}

fn documents(runner: &mut CassieStressRunner) {
    kernel(
        runner,
        "core_jsonb_validate",
        TYPICAL,
        document,
        jsonb_format::validate,
        |result| assert_eq!(result, Ok(())),
    );
    kernel(
        runner,
        "core_jsonb_invalid",
        TYPICAL,
        || json!({"a": [1, "x\0"]}),
        jsonb_format::validate,
        |result| assert_eq!(result.expect_err("NUL").sqlstate, "22P05"),
    );
    kernel(
        runner,
        "core_jsonb_format",
        HEAVY,
        document,
        jsonb_format::format,
        |result| {
            assert_eq!(
                result.expect("JSONB"),
                r#"{"a": true, "long": ["x\ny", null, {"z": 12}]}"#
            );
        },
    );
    text(
        runner,
        "core_jsonb_sparse",
        TYPICAL,
        "1.23000e10000",
        number,
        |result| assert_eq!(result.expect("number").canonical_json(), "123e9998"),
    );
    kernel(
        runner,
        "core_jsonb_compare",
        TYPICAL,
        || {
            let tokens = |s| {
                [
                    Token::Array(2),
                    Token::Null,
                    Token::Number(number(s).expect("JSONB")),
                ]
            };
            (tokens("0.00012"), tokens("12e-5"))
        },
        |(left, right)| jsonb_key::compare_tokens(left, right),
        |order| assert_eq!(order, Ordering::Equal),
    );
    kernel(
        runner,
        "core_json_clone",
        HEAVY,
        || Value::Json(serde_json::Value::Array(vec![document(); 32])),
        Clone::clone,
        |result| {
            assert_eq!(
                result,
                Value::Json(serde_json::Value::Array(vec![document(); 32]))
            );
        },
    );
}

fn bounded_array() -> SqlArray {
    SqlArray::new(
        vec![ArrayDimension {
            length: 3,
            lower_bound: -1,
        }],
        vec![Value::from("a,b"), Value::Null, Value::from("NULL")],
    )
    .expect("bounded text array")
}

fn key(value: &Value) -> SemanticValue {
    SemanticValue::from_value(value)
}

fn arrays(runner: &mut CassieStressRunner) {
    kernel(
        runner,
        "core_array_nested",
        TYPICAL,
        || json!([[1, null], [2, 3]]),
        |rows| SqlArray::from_nested_json(rows, false),
        |result| {
            let array = result.expect("2D");
            assert_eq!(
                array.dimensions(),
                &[ArrayDimension {
                    length: 2,
                    lower_bound: 1
                }; 2]
            );
            assert_eq!(
                array.elements(),
                &[
                    Value::Json(json!(1)),
                    Value::Null,
                    Value::Json(json!(2)),
                    Value::Json(json!(3))
                ]
            );
        },
    );
    kernel(
        runner,
        "core_array_ragged",
        TYPICAL,
        || json!([[1, 2], [3]]),
        |rows| SqlArray::from_nested_json(rows, false),
        |result| {
            assert_eq!(
                result.expect_err("ragged"),
                "multidimensional SQL arrays must be rectangular"
            );
        },
    );
    kernel(
        runner,
        "core_array_text",
        TYPICAL,
        bounded_array,
        |array| array_value::format_text(array, &DataType::Text),
        |result| assert_eq!(result.expect("text"), r#"[-1:1]={"a,b",NULL,"NULL"}"#),
    );
    kernel(
        runner,
        "core_array_storage",
        HEAVY,
        bounded_array,
        SqlArray::to_storage_json,
        |result| {
            assert_eq!(
                result,
                json!({"$cassie_array_v1":{
                    "version":1, "dimensions":[{"length":3, "lower_bound": -1}],
                    "elements":[{"String":"a,b"},"Null",{"String":"NULL"}]
                }})
            );
        },
    );
    kernel(
        runner,
        "core_array_key",
        TYPICAL,
        || Value::Array(bounded_array()),
        key,
        |result| {
            assert_eq!(
                result,
                SemanticValue::SqlArray {
                    dimensions: vec![(3, -1)],
                    elements: vec![
                        SemanticValue::String("a,b".into()),
                        SemanticValue::Null,
                        SemanticValue::String("NULL".into())
                    ]
                }
            );
        },
    );
    kernel(
        runner,
        "core_array_compare",
        TYPICAL,
        || {
            let mut right = bounded_array();
            right.elements_mut()[1] = Value::from("z");
            (Value::Array(bounded_array()), Value::Array(right))
        },
        |(left, right)| compare_values(left, right),
        |order| assert_eq!(order, Ordering::Greater),
    );
}

fn record() -> RecordValue {
    RecordValue::anonymous(vec![
        (Value::Int64(42), DataType::Int),
        (Value::from("x,y"), DataType::Text),
        (Value::Null, DataType::Boolean),
    ])
}

fn document_record(n: &str) -> RecordValue {
    let document = serde_json::from_str(&format!(r#"{{"x":[{n},null]}}"#)).expect("document");
    RecordValue::anonymous(vec![(Value::Json(document), DataType::Jsonb)])
}

fn records(runner: &mut CassieStressRunner) {
    kernel(
        runner,
        "core_record_key",
        HEAVY,
        || document_record("3.00"),
        composite::record_key,
        |key| {
            assert_eq!(key, composite::record_key(&document_record("3")));
            assert_ne!(key, composite::record_key(&document_record("4")));
        },
    );
    kernel(
        runner,
        "core_record_text",
        TYPICAL,
        record,
        |r| composite::format_record(r, default_session()),
        |result| assert_eq!(result, r#"(42,"x,y",)"#),
    );
    kernel(
        runner,
        "core_record_binary",
        TYPICAL,
        record,
        |r| composite::send_record_binary(r, composite::wire::default_field_binary),
        |result| {
            assert_eq!(
                result.expect("record frame"),
                [
                    0, 0, 0, 3, 0, 0, 0, 23, 0, 0, 0, 4, 0, 0, 0, 42, 0, 0, 0, 25, 0, 0, 0, 3,
                    b'x', b',', b'y', 0, 0, 0, 16, 255, 255, 255, 255
                ]
            );
        },
    );
}

fn hash(value: &SemanticValue) -> u64 {
    let mut state = DefaultHasher::new();
    value.hash(&mut state);
    state.finish()
}

fn semantics(runner: &mut CassieStressRunner) {
    kernel(
        runner,
        "core_vector_key",
        TYPICAL,
        || Value::Vector(Vector::new(vec![-0.5; 384])),
        key,
        |result| assert_eq!(result, SemanticValue::Vector(vec![0xbf00_0000; 384])),
    );
    kernel(
        runner,
        "core_semantic_hash",
        SHORT,
        || key(&Value::Float64(42.0)),
        hash,
        |digest| {
            assert_eq!(digest, hash(&key(&Value::Int64(42))));
            assert_ne!(digest, hash(&key(&Value::Int64(43))));
        },
    );
    kernel(
        runner,
        "core_semantic_mixed",
        SHORT,
        || (Value::Int64(42), Value::Float64(42.5)),
        |(a, b)| compare_values(a, b),
        |order| assert_eq!(order, Ordering::Less),
    );
    kernel(
        runner,
        "core_semantic_integer",
        SHORT,
        || (Value::Int64(i64::MAX), Value::Int64(i64::MAX - 1)),
        |(a, b)| compare_values(a, b),
        |order| assert_eq!(order, Ordering::Greater),
    );
    kernel(
        runner,
        "core_semantic_text",
        SHORT,
        || (Value::from("order"), Value::from("orders")),
        |(a, b)| compare_values(a, b),
        |order| assert_eq!(order, Ordering::Less),
    );
    kernel(
        runner,
        "core_semantic_long",
        TYPICAL,
        || {
            let prefix = "猫é".repeat(1024);
            (
                Value::from(format!("{prefix}b")),
                Value::from(format!("{prefix}a")),
            )
        },
        |(a, b)| compare_values(a, b),
        |order| assert_eq!(order, Ordering::Greater),
    );
    kernel(
        runner,
        "core_semantic_legacy",
        SHORT,
        || {
            (
                Value::from("2000-05-01T12:34:56Z"),
                Value::from("2000-05-01T12:34:56.000000Z"),
            )
        },
        |(a, b)| compare_values(a, b),
        |order| assert_eq!(order, Ordering::Greater),
    );
}

fn lanes(runner: &mut CassieStressRunner) {
    for (name, index, expected) in [
        ("core_lane_value", 64, Value::Int64(64)),
        ("core_lane_null", 63, Value::Null),
    ] {
        kernel(
            runner,
            name,
            SHORT,
            || RawLanes::I64 {
                values: (0..65).collect(),
                validity: LaneValidity::Words(vec![u64::MAX >> 1, 1]),
            },
            |lanes| lanes.value_at(index),
            |value| assert_eq!(value, expected),
        );
    }
    kernel(
        runner,
        "core_lane_utf8",
        SHORT,
        || RawLanes::Utf8 {
            bytes: "ab猫".into(),
            offsets: vec![0, 2, 5],
            validity: LaneValidity::Flags(vec![false, true]),
        },
        |lanes| lanes.value_at(1),
        |value| assert_eq!(value, Value::from("猫")),
    );
}
