use std::time::Instant;

use super::{parse_value, parse_value_in_reserved_memory, ValueParseError};
use crate::controls::ExecutionSettings;
use crate::controls::QueryCancellationHandle;
use crate::controls::QueryExecutionControls;
use crate::CassieError;

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(ExecutionSettings::default(), Instant::now())
}

#[test]
fn should_preserve_number_looking_key_as_an_ordinary_json_field() {
    // Arrange
    let controls = controls();
    let input = br#"{"$serde_json::private::Number":"ordinary"}"#;

    // Act
    let actual = parse_value(input, &controls).expect("ordinary JSON parse");

    // Assert
    assert_eq!(
        actual.get(),
        &serde_json::json!({"$serde_json::private::Number": "ordinary"})
    );
}

#[test]
fn should_preserve_raw_value_looking_key_as_an_ordinary_json_field() {
    // Arrange
    let controls = controls();
    let input = br#"{"$serde_json::private::RawValue":"[1,]"}"#;

    // Act
    let actual = parse_value(input, &controls).expect("ordinary JSON parse");

    // Assert
    assert_eq!(
        actual.get(),
        &serde_json::json!({"$serde_json::private::RawValue": "[1,]"})
    );
}

#[test]
fn should_preserve_reserved_looking_keys_inside_nested_objects() {
    // Arrange
    let controls = controls();
    let input = br#"{"nested":{"$serde_json::private::Number":"not-a-number","$serde_json::private::RawValue":"[1,]"}}"#;

    // Act
    let actual = parse_value(input, &controls).expect("ordinary JSON parse");

    // Assert
    assert_eq!(
        actual.get(),
        &serde_json::json!({"nested": {"$serde_json::private::Number": "not-a-number", "$serde_json::private::RawValue": "[1,]"}})
    );
}

#[test]
fn should_resolve_escaped_duplicate_object_keys_before_value_materialization() {
    // Arrange
    let controls = controls();
    let input = br#"{"$serde_json::private::Number":"first","$serde_json\u003a\u003aprivate::Number":"last"}"#;

    // Act
    let actual = parse_value(input, &controls).expect("ordinary JSON parse");

    // Assert
    assert_eq!(
        actual.get(),
        &serde_json::json!({"$serde_json::private::Number": "last"})
    );
}

#[test]
fn should_preserve_exact_json_number_lexeme_during_materialization() {
    // Arrange
    let controls = controls();
    let input = br#"{"exact":1.2300e+5}"#;

    // Act
    let actual = parse_value(input, &controls).expect("ordinary JSON parse");

    // Assert
    assert_eq!(
        actual.get()["exact"].as_number().expect("number").as_str(),
        "1.2300e+5"
    );
}

#[test]
fn should_retain_json_parse_reservation_until_the_materialized_value_drops() {
    // Arrange
    let controls = controls();
    let input =
        br#"{"$serde_json::private::Number":"ordinary","$serde_json::private::RawValue":"[1,]"}"#;

    // Act
    let actual = parse_value(input, &controls).expect("ordinary JSON parse");

    // Assert
    assert!(actual.accounted_bytes() >= input.len());
    assert!(controls.current_query_memory_bytes() > 0);
    drop(actual);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_release_json_parse_reservations_after_invalid_input() {
    // Arrange
    let controls = controls();

    // Act
    let result = parse_value(b"[1,]", &controls);

    // Assert
    assert!(matches!(result, Err(ValueParseError::Invalid)));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_reject_json_materialization_before_parsing_when_its_bound_exceeds_budget() {
    // Arrange
    let limits = ExecutionSettings {
        query_memory_budget_bytes: 0,
        ..ExecutionSettings::default()
    };
    let controls = QueryExecutionControls::from_limits(limits, Instant::now());

    // Act
    let result = parse_value(b"null", &controls);

    // Assert
    assert!(matches!(
        result,
        Err(ValueParseError::Controlled(CassieError::ResourceLimit(_)))
    ));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_release_json_materialization_reservation_when_canceled() {
    // Arrange
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        ExecutionSettings::default(),
        Instant::now(),
        cancellation.clone(),
    );
    cancellation.cancel();

    // Act
    let result = parse_value(br#"{"key":"value"}"#, &controls);

    // Assert
    assert!(matches!(
        result,
        Err(ValueParseError::Controlled(CassieError::QueryCanceled))
    ));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #2421.
#[test]
fn should_restore_exact_deadline_checks_given_a_failed_stored_document_parse() {
    // Arrange
    let controls = controls();
    let malformed = format!("[{},", "1,".repeat(1024));

    // Act
    let parsed = parse_value(malformed.as_bytes(), &controls);
    let before = QueryExecutionControls::deadline_reads();
    let first = controls.check_json_work();
    let second = controls.check_json_work();

    // Assert
    assert!(matches!(parsed, Err(ValueParseError::Invalid)));
    assert!(first.is_ok() && second.is_ok());
    assert_eq!(QueryExecutionControls::deadline_reads() - before, 2);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #2421.
#[test]
fn should_stop_at_the_structural_checkpoint_given_an_expired_stored_document() {
    // Arrange
    let mut controls = controls();
    let cancellation = QueryCancellationHandle::new();
    let canceled = QueryExecutionControls::with_cancellation(
        ExecutionSettings::default(),
        Instant::now(),
        cancellation.clone(),
    );

    // Act
    let (expired, stopped) = super::super::stored_work::within(|| {
        controls.check_json_work().expect("initial work");
        controls.deadline = Some(Instant::now());
        for _ in 1..128 {
            controls
                .check_json_work()
                .expect("within the structural interval");
        }
        let expired = controls.check_json_work();
        cancellation.cancel();
        (expired, canceled.check_json_work())
    });

    // Assert
    assert!(matches!(expired, Err(CassieError::DeadlineExceeded)));
    assert!(matches!(stopped, Err(CassieError::QueryCanceled)));
    assert!(matches!(
        controls.check_interruption(),
        Err(CassieError::DeadlineExceeded)
    ));
}

/// Refs #2421. Small tokens must not pay a clock read on each allocation.
#[test]
fn should_bound_clock_reads_given_many_short_numbers_and_strings() {
    // Arrange
    let controls = QueryExecutionControls::from_limits(
        ExecutionSettings {
            query_timeout_ms: 30_000,
            ..ExecutionSettings::default()
        },
        Instant::now(),
    );
    let source = format!("[{}0]", r#"1,"a","#.repeat(1024));

    // Act
    let before = QueryExecutionControls::deadline_reads();
    let parsed = parse_value(source.as_bytes(), &controls).unwrap();
    let reads = QueryExecutionControls::deadline_reads() - before;

    // Assert
    assert_eq!(parsed.get().as_array().unwrap().len(), 2049);
    assert!(
        reads <= source.len().div_ceil(8) + 16,
        "{reads} clock reads"
    );
    drop(parsed);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #2098. A small document takes the direct parser. It must answer as the
/// arena does, for values, number spellings, duplicate keys and refusals.
#[test]
fn should_parse_small_documents_as_the_arena_does() {
    // Arrange
    let documents = [
        r#"{"row": 1, "name": "a\nb", "list": [1.50, null, true, {}]}"#,
        r#"{"a": 1, "b": 2, "a": {"c": [3]}}"#,
        r"[1E5, 1e-05, -0, -0.0, 1.2300e+5, 0.10, 123456789012345678901234567890, 1e400]",
        r#"{"$serde_json::private::Number": "x"}"#,
        r#"{"\u0024serde_json::private::RawValue": "[1,]"}"#,
        r#""\ud83d\ude00 \/ \b\f\r\t""#,
        " \t\r\n [ ] \n",
        "\"\u{e9}\u{1f600}\"",
        "null",
        "",
        " ",
        "[1,]",
        "{\"a\" 1}",
        "{\"a\": 1} x",
        "01",
        "+1",
        "1.",
        ".5",
        "1e",
        "-",
        "NaN",
        "nul",
        "\"a",
        "\"a\u{1}\"",
        r#""\ud800""#,
        r#""\x""#,
        "\u{feff}1",
        "{1: 2}",
    ];
    let nested = [100, 127, 128, 129, 400]
        .map(|depth| format!("{}{}", "[".repeat(depth), "]".repeat(depth)));
    let invalid_utf8: [&[u8]; 3] = [b"\"\xff\"", b"\"\xed\xa0\x80\"", b"\xff"];
    let inputs = documents
        .iter()
        .map(|text| text.as_bytes())
        .chain(nested.iter().map(String::as_bytes))
        .chain(invalid_utf8);

    // Act
    let differences = inputs
        .filter_map(|input| {
            let controls = controls();
            let answer = |parsed: Result<serde_json::Value, ValueParseError>| match parsed {
                Ok(value) => format!("{value:?}"),
                Err(error) => format!("{error:?}"),
            };
            let direct = answer(parse_value(input, &controls).map(|value| value.into_parts().0));
            let arena = answer(parse_value_in_reserved_memory(input, &controls));
            (direct != arena || controls.current_query_memory_bytes() != 0)
                .then(|| format!("{input:?}: {direct} against {arena}"))
        })
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(differences, Vec::<String>::new());
}

/// Refs #2098. The one lease of a small document covers its value and the
/// scratch space of the parser, and only the value stays charged.
#[test]
fn should_keep_only_the_value_of_a_small_document_charged() {
    // Arrange
    let controls = controls();
    let input = br#"{"row": 1, "name": "a\nb"}"#;
    let retained = super::super::super::json::decoded_text_bytes(input).expect("bound");

    // Act
    let parsed = parse_value(input, &controls).expect("ordinary JSON parse");

    // Assert
    assert_eq!(parsed.accounted_bytes(), retained);
    assert_eq!(controls.current_query_memory_bytes(), retained);
    assert_eq!(
        controls.peak_query_memory_bytes(),
        retained + 4 * input.len()
    );
}
