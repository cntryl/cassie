use std::{
    cmp::Ordering,
    hint::black_box,
    mem::{discriminant, size_of},
};

use cassie_bench_support::stress::CassieStressRunner;
use cassie_core::types::{jsonb_format, Value};
use cassie_runtime::{
    accounted::{
        compact_json, json,
        json_arena::{
            build_object_keys_from_map, canonical_jsonb_text, compare_jsonb_candidate,
            parse_existence_candidate, parse_text_array_candidate, parse_value,
            parse_value_in_reserved_memory, InspectionRoot,
        },
    },
    controls::QueryExecutionControls,
};
use serde_json::{json, Map, Value as Json};

use super::{batch, SCALES};

pub(super) const DOCUMENTS: [&str; 8] = [
    "null",
    r#"{"a":1,"a":2,"z":[null,true]}"#,
    r#"["\u00e9",1.25e3,{"arr":[1,2]}]"#,
    r#"{"nest":{"quote":"x\"y","note":"𝄞"}}"#,
    r#"{"bool":false,"n":123456789012345678901234567890}"#,
    r#"{"é":3,"aa":1,"a":-0.00,"zzz":1e-3}"#,
    r#"[["one","two"],["three","four"]]"#,
    r#"{"empty":[],"object":{},"backslash":"\\"}"#,
];

struct Document {
    raw: String,
    value: Json,
    compact: String,
    canonical: String,
    owned_decode_bytes: usize,
    serialized_decode_bytes: usize,
}

fn documents(count: usize) -> Vec<Document> {
    (0..count)
        .map(|index| {
            let seed = DOCUMENTS[index % DOCUMENTS.len()];
            // Periodic larger value, including escaped and direct codepoints.
            let raw = if index % DOCUMENTS.len() == 7 {
                format!(
                    r#"{{"payload":"{}","nested":{seed}}}"#,
                    r"雪\u0061".repeat(128)
                )
            } else {
                seed.to_owned()
            };
            let value = serde_json::from_str(&raw).expect("independent JSON oracle");
            let compact = serde_json::to_string(&value).expect("compact oracle");
            let canonical = jsonb_format::format(&value).expect("core JSONB oracle");
            let owned_decode_bytes =
                json::decoded_text_bytes(raw.as_bytes()).expect("text decode bound");
            let serialized_decode_bytes =
                json::serialized_decode_bytes(raw.len()).expect("serialized decode bound");
            Document {
                raw,
                value,
                compact,
                canonical,
                owned_decode_bytes,
                serialized_decode_bytes,
            }
        })
        .collect()
}

fn parse_then_write(documents: &[Document], controls: &QueryExecutionControls, check: bool) {
    for document in documents {
        let parsed = parse_value(document.raw.as_bytes(), controls).expect("accounted JSON");
        let text = compact_json::serialize(black_box(parsed.get()), controls).expect("text");
        if check {
            assert_eq!(parsed.get(), &document.value);
            assert_eq!(parsed.accounted_bytes(), document.owned_decode_bytes);
            if document.value.is_null() {
                let null_decode_bytes = size_of::<Json>() + 3 * "null".len();
                assert_eq!(parsed.accounted_bytes(), null_decode_bytes);
            }
            assert_eq!(text.as_str(), document.compact);
            assert!(
                controls.current_query_memory_bytes()
                    >= document.owned_decode_bytes + text.as_str().len()
            );
        }
        black_box(&text);
    }
}

fn reserve_then_build(documents: &[Document], controls: &QueryExecutionControls, check: bool) {
    let bytes = documents
        .iter()
        .map(|document| document.serialized_decode_bytes + size_of::<Json>())
        .sum();
    let memory = controls
        .reserve_query_memory(bytes)
        .expect("one collection owner");
    let values: Vec<_> = documents
        .iter()
        .map(|document| {
            parse_value_in_reserved_memory(document.raw.as_bytes(), controls)
                .expect("value under caller reservation")
        })
        .collect();
    if check {
        assert_eq!(controls.current_query_memory_bytes(), bytes);
        assert!(values
            .iter()
            .eq(documents.iter().map(|document| &document.value)));
    }
    black_box(&values);
    drop(values);
    drop(memory);
}

fn canonicalize(documents: &[Document], controls: &QueryExecutionControls, check: bool) {
    let directory = controls
        .reserve_query_memory(documents.len() * size_of::<compact_json::OwnedJsonText>())
        .expect("output directory");
    let output: Vec<_> = documents
        .iter()
        .map(|document| {
            canonical_jsonb_text(document.raw.as_bytes(), controls)
                .unwrap_or_else(|_| panic!("valid binary-compatible JSONB text"))
        })
        .collect();
    if check {
        assert!(output
            .iter()
            .map(compact_json::OwnedJsonText::as_str)
            .eq(documents.iter().map(|document| document.canonical.as_str())));
        let retained_text = output.iter().map(|text| text.as_str().len()).sum::<usize>();
        assert!(controls.current_query_memory_bytes() >= directory.bytes() + retained_text);
    }
    black_box(&output);
    drop(output);
    drop(directory);
}

type Comparison = (&'static str, &'static str, Ordering);

fn compare_documents(rows: usize) -> Vec<Comparison> {
    const CASES: [Comparison; 8] = [
        (
            r#"{"abc":1.000,"z":[1E2,"\u00e9",null]}"#,
            r#"{"z":[100.000,"é",null],"abc":1}"#,
            Ordering::Equal,
        ),
        (
            r#"{"abc":{"row":[1,2,3]}}"#,
            r#"{"abc":{"row":[1,2,4]}}"#,
            Ordering::Less,
        ),
        (r#"[{"x":"d"}]"#, r#"[{"x":"a"}]"#, Ordering::Greater),
        ("1e-120", "2e-120", Ordering::Less),
        ("-0.00000125", "-0.00000126", Ordering::Greater),
        ("-0.00", "0", Ordering::Equal),
        (r#""\uD834\uDD1E""#, r#""𝄞""#, Ordering::Equal),
        ("-101", "100.10", Ordering::Less),
    ];
    CASES.into_iter().cycle().take(rows).collect()
}

fn compare(documents: &[Comparison], controls: &QueryExecutionControls, check: bool) {
    let mut less = 0;
    let mut expected_less = 0;
    for &(left, right, expected) in documents {
        let ordering = compare_jsonb_candidate(left, right, controls)
            .expect("comparison within controls")
            .expect("recognized values");
        less += usize::from(ordering == Ordering::Less);
        if check {
            assert_eq!(ordering, expected, "{left} vs {right}");
            expected_less += usize::from(expected == Ordering::Less);
        }
    }
    if check {
        assert_eq!(less, expected_less);
    }
    black_box(less);
}

type Inspection = (&'static str, &'static str, bool, InspectionRoot);

fn inspections(rows: usize) -> Vec<Inspection> {
    [
        (
            r#"{"hit":null,"a":[1,true],"z":"x"}"#,
            "hit",
            true,
            InspectionRoot::Object,
        ),
        (
            r#"{"nested":{"hit":1}}"#,
            "hit",
            false,
            InspectionRoot::Object,
        ),
        (
            r#"["no",null,{"hit":0},"h\u0069t"]"#,
            "hit",
            true,
            InspectionRoot::Array(4),
        ),
        (
            r#"["no",null,{"hit":0}]"#,
            "hit",
            false,
            InspectionRoot::Array(3),
        ),
        (r#""é""#, "é", true, InspectionRoot::String),
        ("null", "x", false, InspectionRoot::Null),
        ("false", "false", false, InspectionRoot::Boolean),
        ("333", "333", false, InspectionRoot::Number),
    ]
    .into_iter()
    .cycle()
    .take(rows)
    .collect()
}

fn inspect(rows: &[Inspection], controls: &QueryExecutionControls, check: bool) {
    let mut matches = 0;
    for (raw, key, expected, shape) in rows {
        let document = parse_existence_candidate(raw, controls)
            .expect("inspection controls")
            .expect("JSON value");
        let exists = document.contains(key).expect("lookup");
        let root = document.inspection_root().expect("root shape");
        matches += usize::from(exists);
        if check {
            assert_eq!(exists, *expected);
            assert_eq!(discriminant(&root), discriminant(shape));
            if let (InspectionRoot::Array(actual), InspectionRoot::Array(expected)) = (root, *shape)
            {
                assert_eq!(actual, expected);
            }
            assert!(controls.current_query_memory_bytes() > 0);
        }
        black_box(root);
    }
    black_box(matches);
}

struct KeyDocuments {
    raw: Vec<String>,
    maps: Vec<Map<String, Json>>,
    expected: Vec<Value>,
}

fn key_documents(rows: usize) -> KeyDocuments {
    let mut input = KeyDocuments {
        raw: Vec::with_capacity(rows),
        maps: Vec::with_capacity(rows),
        expected: Vec::with_capacity(rows),
    };
    for row in 0..rows {
        let keys = if row % 8 == 7 { 32 } else { 4 };
        // Vary widths and ordering, including equal-byte-length ASCII and non-ASCII.
        let mut parts = vec![
            r#""é":0"#.to_owned(),
            r#""zz":1"#.to_owned(),
            r#""a":2"#.to_owned(),
        ];
        parts.extend(
            (0..keys)
                .rev()
                .map(|number| format!(r#""key-{number:02}":null"#)),
        );
        let raw = format!("{{{}}}", parts.join(","));
        let map: Map<String, Json> = serde_json::from_str(&raw).expect("object");
        let mut ordered_keys = vec!["a".to_owned()];
        ordered_keys.extend((0..keys).map(|number| format!("key-{number:02}")));
        ordered_keys.extend(["zz".to_owned(), "é".to_owned()]);
        input.expected.push(Value::Json(json!(ordered_keys)));
        input.raw.push(raw);
        input.maps.push(map);
    }
    input
}

fn object_keys(rows: &KeyDocuments, controls: &QueryExecutionControls, check: bool) {
    for (raw, expected) in rows.raw.iter().zip(&rows.expected) {
        let document = parse_existence_candidate(raw, controls)
            .expect("controls")
            .expect("JSON object");
        let (value, memory) = document
            .object_keys(controls)
            .expect("key scan")
            .expect("object key result")
            .into_parts();
        if check {
            assert_eq!(value, *expected);
            assert!(memory.bytes() > 0);
        }
        black_box(&value);
        drop(value);
        drop(memory);
    }
}

fn object_keys_map(rows: &KeyDocuments, controls: &QueryExecutionControls, check: bool) {
    for (map, expected) in rows.maps.iter().zip(&rows.expected) {
        let (value, memory) = build_object_keys_from_map(map, controls)
            .expect("keys from source map")
            .into_parts();
        if check {
            assert_eq!(value, *expected);
            assert!(memory.bytes() > 0);
        }
        black_box(&value);
        drop(value);
        drop(memory);
    }
}

type Path = (&'static str, [Option<&'static str>; 4]);

fn paths(rows: usize) -> Vec<Path> {
    [
        (
            r#"["a",null,"é","\u0062"]"#,
            [Some("a"), None, Some("é"), Some("b")],
        ),
        (
            r#"["number","date","𝄞",null]"#,
            [Some("number"), Some("date"), Some("𝄞"), None],
        ),
    ]
    .into_iter()
    .cycle()
    .take(rows)
    .collect()
}

fn read_paths(rows: &[Path], controls: &QueryExecutionControls, check: bool) {
    for (raw, expected) in rows {
        let path = parse_text_array_candidate(raw, controls)
            .expect("path controls")
            .expect("path array");
        assert_eq!(path.len(), expected.len());
        for (index, want) in expected.iter().enumerate() {
            let got = path.get(index).expect("path position");
            if check {
                assert_eq!(got, *want);
            }
            let _ = black_box(got);
        }
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    for scale in SCALES {
        batch(
            runner,
            "runtime_json_owned_values",
            scale,
            None,
            || documents(scale),
            |input, controls, check| parse_then_write(input, controls, check),
        );
        batch(
            runner,
            "runtime_json_reserved_values",
            scale,
            Some(64 * 1024 * 1024),
            || documents(scale),
            |input, controls, check| reserve_then_build(input, controls, check),
        );
        batch(
            runner,
            "runtime_jsonb_canonical",
            scale,
            None,
            || documents(scale),
            |input, controls, check| canonicalize(input, controls, check),
        );
        batch(
            runner,
            "runtime_jsonb_compare",
            scale,
            None,
            || compare_documents(scale),
            |input, controls, check| compare(input, controls, check),
        );
        batch(
            runner,
            "runtime_jsonb_inspect",
            scale,
            None,
            || inspections(scale),
            |input, controls, check| inspect(input, controls, check),
        );
        batch(
            runner,
            "runtime_jsonb_object_keys",
            scale,
            None,
            || key_documents(scale),
            object_keys,
        );
        batch(
            runner,
            "runtime_jsonb_object_keys_map",
            scale,
            None,
            || key_documents(scale),
            object_keys_map,
        );
        batch(
            runner,
            "runtime_jsonb_path",
            scale,
            None,
            || paths(scale),
            |input, controls, check| read_paths(input, controls, check),
        );
    }
}
