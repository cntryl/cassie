use std::time::Instant;

use super::{Cursor, CursorError, Position};
use crate::controls::ExecutionSettings;
use crate::controls::QueryCancellationHandle;
use crate::controls::QueryExecutionControls;
use crate::CassieError;

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(ExecutionSettings::default(), Instant::now())
}

#[test]
fn should_track_consumed_with_peek_positions_as_utf8_bytes() {
    // Arrange
    let controls = controls();
    let mut cursor = Cursor::from_str("a\né", &controls);

    // Act / Assert
    // Assert
    assert_eq!(
        cursor.position(),
        Position {
            offset: 0,
            line: 1,
            column: 0
        }
    );
    assert_eq!(
        cursor.peek_position().expect("peek"),
        Position {
            offset: 1,
            line: 1,
            column: 1
        }
    );
    assert_eq!(cursor.next().expect("next"), Some(b'a'));
    assert_eq!(
        cursor.peek_position().expect("peek"),
        Position {
            offset: 2,
            line: 2,
            column: 0
        }
    );
    assert_eq!(cursor.next().expect("newline"), Some(b'\n'));
    assert_eq!(cursor.next().expect("first byte"), Some(0xc3));
    assert_eq!(cursor.next().expect("second byte"), Some(0xa9));
    assert_eq!(
        cursor.position(),
        Position {
            offset: 4,
            line: 2,
            column: 2
        }
    );
    assert_eq!(cursor.next().expect("eof"), None);
    assert_eq!(cursor.peek_position().expect("eof peek"), cursor.position());
}

#[test]
fn should_skip_only_json_whitespace() {
    // Arrange
    let controls = controls();
    let mut cursor = Cursor::from_str("\r\n\t x\u{a0}", &controls);

    // Act
    let next = cursor.skip_whitespace().expect("skip");

    // Assert
    assert_eq!(next, Some(b'x'));
    assert_eq!(
        cursor.position(),
        Position {
            offset: 4,
            line: 2,
            column: 2
        }
    );
    assert_eq!(cursor.next().expect("x"), Some(b'x'));
    assert_eq!(cursor.skip_whitespace().expect("nbsp"), Some(0xc2));
}

#[test]
fn should_validate_full_binary_utf8_before_exposing_cursor() {
    // Arrange
    let controls = controls();
    let invalid_syntax_then_invalid_utf8 = b"\x7bx\xff";

    // Act / Assert
    // Assert
    assert!(matches!(
        Cursor::from_bytes(invalid_syntax_then_invalid_utf8, &controls),
        Err(CursorError::InvalidUtf8)
    ));
    assert!(matches!(
        Cursor::from_bytes(b"\xf0\x9f\x99", &controls),
        Err(CursorError::InvalidUtf8)
    ));
}

#[test]
fn should_validate_utf8_that_crosses_a_validation_chunk_boundary() {
    // Arrange
    let controls = controls();
    let mut bytes = vec![b'x'; 1023];
    bytes.extend_from_slice("🙂é".as_bytes());

    // Act
    let cursor = Cursor::from_bytes(&bytes, &controls).expect("valid utf8");

    // Assert
    assert_eq!(
        cursor.position(),
        Position {
            offset: 0,
            line: 1,
            column: 0
        }
    );
    assert_eq!(cursor.peek(), Some(b'x'));
}

#[test]
fn should_validate_each_multibyte_split_with_reject_invalid_continuations() {
    // Arrange
    let controls = controls();

    // Act / Assert
    for scalar in ["é", "€", "🙂"] {
        for split in 1..scalar.len() {
            let mut bytes = vec![b'x'; 1024 - split];
            bytes.extend_from_slice(scalar.as_bytes());
            // Assert
            assert!(
                Cursor::from_bytes(&bytes, &controls).is_ok(),
                "{scalar} split {split}"
            );
            let final_index = bytes.len() - 1;
            bytes[final_index] = b'x';
            assert!(matches!(
                Cursor::from_bytes(&bytes, &controls),
                Err(CursorError::InvalidUtf8)
            ));
            bytes.truncate(final_index);
            assert!(matches!(
                Cursor::from_bytes(&bytes, &controls),
                Err(CursorError::InvalidUtf8)
            ));
        }
    }
}

#[test]
fn should_cap_peek_position_at_empty_with_newline_end_of_input() {
    // Arrange
    let controls = controls();
    let empty = Cursor::from_str("", &controls);
    let mut newline = Cursor::from_str("\n", &controls);

    // Act / Assert
    // Assert
    assert_eq!(
        empty.peek_position().expect("empty"),
        Position {
            offset: 0,
            line: 1,
            column: 0
        }
    );
    assert_eq!(
        newline.peek_position().expect("newline"),
        Position {
            offset: 1,
            line: 2,
            column: 0
        }
    );
    assert_eq!(newline.next().expect("next"), Some(b'\n'));
    assert_eq!(
        newline.peek_position().expect("eof"),
        Position {
            offset: 1,
            line: 2,
            column: 0
        }
    );
}

#[test]
fn should_cancel_after_a_real_binary_utf8_validation_chunk() {
    // Arrange
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        ExecutionSettings::default(),
        Instant::now(),
        cancellation.clone(),
    );
    let bytes = vec![b'x'; 1025];

    // Act
    let result = Cursor::from_bytes_observed(&bytes, &controls, || cancellation.cancel());

    // Assert
    assert!(matches!(
        result,
        Err(CursorError::Interrupted(CassieError::QueryCanceled))
    ));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #2421.
#[test]
fn should_read_the_deadline_by_block_when_parsing_stored_json_whitespace() {
    use super::super::parse_value;

    // Arrange
    let controls = QueryExecutionControls::from_limits(
        ExecutionSettings {
            query_timeout_ms: 30_000,
            ..ExecutionSettings::default()
        },
        Instant::now(),
    );
    let source = format!("{}null", " ".repeat(4 * 1024));
    let before = QueryExecutionControls::deadline_reads();

    // Act
    let result = parse_value(source.as_bytes(), &controls);
    let reads = QueryExecutionControls::deadline_reads() - before;

    // Assert
    assert!(result.is_ok());
    assert!(
        (1..=128).contains(&reads),
        "observed {reads} deadline reads"
    );
    drop(result);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #2421.
#[test]
fn should_stop_cursor_at_the_next_block_after_cancellation() {
    // Arrange
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        ExecutionSettings::default(),
        Instant::now(),
        cancellation.clone(),
    );
    let source = "x".repeat(1025);
    let mut cursor = Cursor::from_str(&source, &controls);
    assert_eq!(cursor.next().expect("first byte"), Some(b'x'));

    // Act
    cancellation.cancel();
    for _ in 1..1024 {
        assert_eq!(cursor.next().expect("rest of first block"), Some(b'x'));
    }
    let stopped = cursor.next();

    // Assert
    assert!(matches!(
        stopped,
        Err(CursorError::Interrupted(CassieError::QueryCanceled))
    ));
    assert_eq!(cursor.position().offset, 1024);
}

/// Refs #2421.
#[test]
fn should_stop_cursor_at_the_next_block_after_the_deadline() {
    // Arrange
    let controls = controls();
    let source = "x".repeat(1025);
    let mut cursor = Cursor::from_str(&source, &controls);
    assert_eq!(cursor.next().expect("first byte"), Some(b'x'));

    // Act
    cursor.controls.deadline = Some(Instant::now());
    for _ in 1..1024 {
        assert_eq!(cursor.next().expect("rest of first block"), Some(b'x'));
    }
    let stopped = cursor.next();

    // Assert
    assert!(matches!(
        stopped,
        Err(CursorError::Interrupted(CassieError::DeadlineExceeded))
    ));
    assert_eq!(cursor.position().offset, 1024);
}

/// Refs #2421.
#[test]
fn should_read_the_deadline_by_block_when_parsing_a_stored_json_string() {
    use super::super::parse_value;

    // Arrange
    let controls = QueryExecutionControls::from_limits(
        ExecutionSettings {
            query_timeout_ms: 30_000,
            ..ExecutionSettings::default()
        },
        Instant::now(),
    );
    let expected = "aé🙂Z".repeat(512);
    let source = serde_json::to_vec(&expected).expect("serialize JSON string");
    let before = QueryExecutionControls::deadline_reads();

    // Act
    let result = parse_value(&source, &controls).expect("parse stored JSON");
    let reads = QueryExecutionControls::deadline_reads() - before;

    // Assert
    assert_eq!(result.get().as_str(), Some(expected.as_str()));
    assert!(
        (1..=128).contains(&reads),
        "observed {reads} deadline reads"
    );
    drop(result);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #2421.
#[test]
fn should_count_byte_checks_separately_from_dense_document_work() {
    use super::super::parse_value;
    use super::INTERRUPTION_BLOCK_BYTES;

    // Arrange
    let controls = QueryExecutionControls::from_limits(
        ExecutionSettings {
            query_timeout_ms: 30_000,
            ..ExecutionSettings::default()
        },
        Instant::now(),
    );
    let expected = (0..64)
        .map(|index| {
            (
                format!("field_{index:02}"),
                serde_json::Value::from("x".repeat(48)),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    let expected = serde_json::Value::Object(expected);
    let source = serde_json::to_string(&expected).expect("serialize dense object");
    let mut cursor = Cursor::from_str(&source, &controls);

    // Act
    let before = QueryExecutionControls::deadline_reads();
    while cursor.next().expect("consume byte").is_some() {}
    let after_bytes = QueryExecutionControls::deadline_reads();
    let before_parse = super::BYTE_CHECKS.with(std::cell::Cell::get);
    let parsed = parse_value(source.as_bytes(), &controls).expect("parse dense object");
    let parse_checks = QueryExecutionControls::deadline_reads() - after_bytes;
    let parse_byte_checks = super::BYTE_CHECKS.with(std::cell::Cell::get) - before_parse;

    // Assert
    let byte_checks = after_bytes - before;
    assert_eq!(
        byte_checks,
        source.len().div_ceil(INTERRUPTION_BLOCK_BYTES) + 1
    );
    // The parser tests EOF with skip_whitespace's final peek, whereas the
    // standalone cursor above requests one more byte.
    assert_eq!(
        parse_byte_checks + 1,
        byte_checks,
        "the parser must preserve the source block"
    );
    assert!(parse_checks >= parse_byte_checks);
    // Count the whole ordinary parse, including tree work and materialization.
    // The wider bound accounts for work on keys as well as the byte checkpoints.
    assert!(
        parse_checks <= source.len().div_ceil(32) + 16,
        "dense document required {parse_checks} deadline reads"
    );
    assert_eq!(parsed.get(), &expected);
    drop(parsed);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    println!(
        "bytes={} byte_checks={byte_checks} parse_byte_checks={parse_byte_checks} parse_checks={parse_checks}",
        source.len()
    );
}
