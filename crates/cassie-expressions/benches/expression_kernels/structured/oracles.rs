//! Independent expectation fixtures for structured expression benchmarks.

use cassie_core::types::extended::temporal::interval::Interval;
use cassie_core::types::{ArrayDimension, SqlArray, TypedValue, Value};
use serde_json::json;
use serde_json::Value as JsonValue;

pub(super) const JSON_EQUALITY: [((&str, &str), Option<bool>); 8] = [
    (
        (
            r#"{"id":7,"a":[null,1.25,{"ok":true}]}"#,
            r#"{"a":[null,125e-2,{"ok":true}],"id":7.0}"#,
        ),
        Some(true),
    ),
    (
        (r#"{"a":[1,2],"b":null}"#, r#"{"b":null,"a":[2,1]}"#),
        Some(false),
    ),
    (("[[0],{}]", "[[0.00],{}]"), Some(true)),
    (
        (
            r#"{"β":{"text":"café"}}"#,
            r#"{"\u03b2":{"text":"caf\u00e9"}}"#,
        ),
        Some(true),
    ),
    (
        (r#"{"a":9007199254740993}"#, r#"{"a":9007199254740992}"#),
        Some(false),
    ),
    (("[1,null,3]", "[1,3]"), Some(false)),
    ((r#"["7",true]"#, "[7,true]"), Some(false)),
    ((r#"{"broken":"#, "{}"), None),
];

pub(super) const JSON_NUMBERS: [((&str, &str), bool); 8] = [
    (("1.25", "125e-2"), true),
    (("0.00100", "1e-3"), true),
    (("12345678901234567890.00", "12345678901234567890"), true),
    (("-48000", "-48e3"), true),
    (("9007199254740993", "9007199254740992.0"), false),
    (("-7.25", "7.25"), false),
    (("0.12345678901234567890", "0.12345678901234567891"), false),
    (("55.00", "550"), false),
];

pub(super) const FIELD_LOOKUPS: [((&str, &str), Option<&str>); 8] = [
    (
        (r#"{"a":{"q":[1,null]},"β":7}"#, "a"),
        Some(r#"{"q":[1,null]}"#),
    ),
    ((r#"{"β":7,"a":[0,1]}"#, "β"), Some("7")),
    (
        (r#"{"status":"ready","payload":{"name":"é"}}"#, "payload"),
        Some(r#"{"name":"é"}"#),
    ),
    (
        (r#"{"active":false,"missing":null}"#, "missing"),
        Some("null"),
    ),
    ((r#"{"a":1,"a":2}"#, "a"), Some("2")),
    ((r#"{"outer":{"k":10},"k":99}"#, "k"), Some("99")),
    ((r#"{"a":{"nested":true}}"#, "nested"), None),
    (("{}", "id"), None),
];

pub(super) const RAW_ARRAYS: [(&str, &[&str]); 8] = [
    ("[1, null, 3]", &["1", "null", "3"]),
    (
        r#"[{"n":2},["é",false]]"#,
        &[r#"{"n":2}"#, r#"["é",false]"#],
    ),
    ("[ 1.00e-3, -4, true ]", &["1.00e-3", "-4", "true"]),
    ("[[], {}]", &["[]", "{}"]),
    (r#"["x,y","NULL",null]"#, &[r#""x,y""#, r#""NULL""#, "null"]),
    ("[[1, 2], [3]]", &["[1, 2]", "[3]"]),
    ("[false,true,0]", &["false", "true", "0"]),
    ("[]", &[]),
];

pub(super) const JSON_FORMAT: [(&str, &str); 8] = [
    (r#"{"zz":[1,null],"a":2}"#, r#"{"a": 2, "zz": [1, null]}"#),
    (
        r#"{"β":0,"b":{"n":3},"aa":4}"#,
        r#"{"b": {"n": 3}, "aa": 4, "β": 0}"#,
    ),
    (
        r#"{"long":0,"x":true,"x":false}"#,
        r#"{"x": false, "long": 0}"#,
    ),
    (
        r#"[{"bb":3,"a":"café"},null]"#,
        r#"[{"a": "café", "bb": 3}, null]"#,
    ),
    (r#"{"none":{},"a":[]}"#, r#"{"a": [], "none": {}}"#),
    (
        r#"{"q":"a\"b","z":["x,y","λ"]}"#,
        r#"{"q": "a\"b", "z": ["x,y", "λ"]}"#,
    ),
    ("[true,-2.25,false]", "[true, -2.25, false]"),
    (r#"{"c":4,"a":3,"b":5}"#, r#"{"a": 3, "b": 5, "c": 4}"#),
];

pub(super) const UNIQUE_KEYS: [(&str, bool); 8] = [
    (r#"{"a":1,"b":[{"a":2},{"a":3}]}"#, true),
    (r#"{"a":{"x":1,"x":2}}"#, false),
    (r#"{"β":1,"\u03b2":2}"#, false),
    (r#"[{"x":1},{"x":2}]"#, true),
    (r#"{"a":null,"a":2}"#, false),
    (r#"{"a":{"x":null},"b":{"x":null}}"#, true),
    (r#"{"café":"x","Café":"y"}"#, true),
    (r#"[null, {"nested":{"k":true,"k":false}}]"#, false),
];

pub(super) fn path_delete(index: usize) -> ((JsonValue, [JsonValue; 3]), JsonValue) {
    let document = json!({
        "rows": [{ "text": "first" }, { "text": "last", "ordinal": index }],
        "retained": true
    });
    let expected = json!({
        "rows": [{ "text": "first" }, { "ordinal": index }],
        "retained": true
    });
    (
        (document, [json!("rows"), json!("-1"), json!("text")]),
        expected,
    )
}

pub(super) fn quoted_array(index: usize) -> (String, SqlArray) {
    let label = format!("café,{index}");
    let input = format!(r#"{{"{label}","NULL",NULL,"a\\b"}}"#);
    let expected = SqlArray::new(
        vec![ArrayDimension {
            length: 4,
            lower_bound: 1,
        }],
        vec![
            Value::String(label),
            Value::String("NULL".into()),
            Value::Null,
            Value::String(r"a\b".into()),
        ],
    )
    .expect("independently assembled 1D array");
    (input, expected)
}

pub(super) fn bounded_array(index: i32) -> (String, SqlArray) {
    let lower = index - 5;
    let upper = lower + 1;
    let input = format!(
        "[{lower}:{upper}][4:5]={{{{{index},NULL}},{{{},9}}}}",
        index + 1
    );
    let expected = SqlArray::new(
        vec![
            ArrayDimension {
                length: 2,
                lower_bound: lower,
            },
            ArrayDimension {
                length: 2,
                lower_bound: 4,
            },
        ],
        vec![
            Value::Int64(i64::from(index)),
            Value::Null,
            Value::Int64(i64::from(index) + 1),
            Value::Int64(9),
        ],
    )
    .expect("independently assembled 2D array");
    (input, expected)
}

pub(super) const INTERVAL_TEMPLATES: [(&str, bool); 8] = [
    ("HH24:MI:SS.FF3", false),
    (r#""DAY" DD HH12"#, false),
    ("FMMonth", true),
    ("TZH:TZM", true),
    ("YYYY-MM-DD", false),
    ("DDDth", false),
    (r#"é"OF" dy"#, true),
    (r#""ü\\"" YYYY"#, false),
];

pub(super) fn utc_second(second: i64) -> TypedValue {
    TypedValue::TimestampTz(second * 1_000_000)
}

pub(super) fn interval_value(index: i32) -> TypedValue {
    TypedValue::Interval(Interval {
        months: index + 1,
        days: index + 2,
        micros: i64::from(index + 3) * 1_000_000,
    })
}

pub(super) fn scalar_text(index: usize) -> String {
    format!("row-{index}:{}", "café".repeat(1 + index * 4))
}

pub(super) fn jsonb_text(index: usize) -> (String, JsonValue) {
    let text = format!(r#"{{"z":null,"a":[{index}.000,{{"text":"caf\u00e9"}}]}}"#);
    (text, json!({"a": [index, {"text": "café"}], "z": null}))
}

pub(super) fn record_fields(index: usize) -> (JsonValue, JsonValue) {
    let scaled = serde_json::from_str(&format!(r#"{{"flags":[true,null],"value":{index}.00}}"#))
        .expect("scaled source JSONB value");
    (scaled, json!({"value": index, "flags": [true, null]}))
}

pub(super) fn key_retained_bytes(
    depth: usize,
    payload_bytes: usize,
    element_bytes: usize,
) -> usize {
    // One root, one child per layer, and the UTF-8 payload at the leaf.
    (depth + 1) * element_bytes + payload_bytes
}
