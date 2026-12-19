use super::{parse, parse_observing};
use crate::controls::ExecutionSettings;
use crate::controls::QueryCancellationHandle;
use crate::controls::QueryExecutionControls;
use std::time::Instant;

fn controls(cancel: QueryCancellationHandle) -> QueryExecutionControls {
    QueryExecutionControls::with_cancellation(&ExecutionSettings::default(), Instant::now(), cancel)
}

#[test]
fn should_retain_value_mode_json_string_with_null_elements() {
    // Arrange
    let controls = controls(QueryCancellationHandle::new());
    let input = "\u{2003}[\"a\", null, \"b\\u0063\"]\u{2003}";
    // Act
    let path = parse(input, &controls)
        .expect("candidate")
        .expect("string array");
    // Assert
    assert_eq!(path.len(), 3);
    assert_eq!(path.get(0).expect("element"), Some("a"));
    assert_eq!(path.get(1).expect("element"), None);
    assert_eq!(path.get(2).expect("element"), Some("bc"));
    assert!(controls.current_query_memory_bytes() > 0);
    drop(path);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_leave_malformed_nonstring_sentinel_with_dimension_forms_to_legacy() {
    // Arrange
    let controls = controls(QueryCancellationHandle::new());
    let inputs = [
        r#"["a",]"#,
        "[1]",
        "[[\"a\"]]",
        r#"[{"$serde_json::private::Number":"bad"}]"#,
        r#"[{"$serde_json::private::Number":"1"}]"#,
        "[0:1]={a,b}",
    ];
    // Act / Assert
    for input in inputs {
        // Assert
        assert!(
            parse(input, &controls).expect("candidate").is_none(),
            "{input}"
        );
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_release_the_arena_after_actual_parse_cancellation() {
    // Arrange
    let cancellation = QueryCancellationHandle::new();
    let controls = controls(cancellation.clone());
    let mut entered = 0;
    // Act
    let result = parse_observing(r#"["a","b"]"#, &controls, || {
        entered += 1;
        cancellation.cancel();
    });
    // Assert
    assert_eq!(entered, 1);
    assert!(result.is_err());
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_enforce_the_measured_value_arena_overlap_budget() {
    // Arrange
    let input = r#"["alpha",null,"beta","gamma"]"#;
    let baseline = controls(QueryCancellationHandle::new());
    let path = parse(input, &baseline).expect("candidate").expect("array");
    let peak = baseline.peak_query_memory_bytes();
    drop(path);
    // Act / Assert
    for (budget, succeeds) in [(peak, true), (peak - 1, false)] {
        let limits = ExecutionSettings {
            query_memory_budget_bytes: budget,
            query_timeout_ms: 0,
            ..ExecutionSettings::default()
        };
        let controls = QueryExecutionControls::from_limits(&limits, Instant::now());
        let result = parse(input, &controls);
        // Assert
        assert_eq!(result.is_ok(), succeeds);
        drop(result);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
