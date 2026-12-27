use super::*;
use crate::config::CassieRuntimeLimits;
use crate::sql::ast::{QueryStatement, SelectItem, WindowFrameExclusion, WindowFrameUnit};
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use std::cell::Cell;
use std::collections::HashMap;
use std::time::Instant;

#[test]
fn should_admit_numeric_range_keys_before_copying_a_column_value() {
    // Arrange
    let parsed = crate::sql::parse_statement(
        "SELECT count(*) OVER (ORDER BY n RANGE BETWEEN 1 PRECEDING AND CURRENT ROW)",
    )
    .expect("window SQL");
    let QueryStatement::Select(select) = parsed.statement else {
        panic!("SELECT");
    };
    let SelectItem::WindowFunction { function, .. } = &select.projection[0] else {
        panic!("window");
    };
    let frame = function.frame.as_ref().expect("explicit frame");
    let value = crate::types::extended::numeric::parse_text(&"9".repeat(300)).expect("numeric key");
    let rows = [BatchRow::new(vec![(
        "n".into(),
        Value::Typed(TypedValue::Numeric(value)),
    )])];
    let functions = HashMap::new();
    let limits = |budget| CassieRuntimeLimits {
        query_memory_budget_bytes: budget,
        query_timeout_ms: 0,
        ..CassieRuntimeLimits::default()
    };
    let ample = QueryExecutionControls::from_limits(&limits(8 * 1024), Instant::now());
    // A single peer group and decimal comparison scratch fit. Evaluation's
    // existing leaf-copy admission for the coefficient and its workspace does not.
    let scarce = QueryExecutionControls::from_limits(&limits(2 * 1024), Instant::now());
    let context = WindowExecutionContext {
        params: &[],
        search_context: None,
        user_functions: &functions,
        session: None,
        controls: &ample,
        evaluate: None,
        output_memory: None,
    };

    // Act
    let admitted = frame_range_bounds(0, &[0], &rows, function, frame, &context);
    let denied = frame_range_bounds(
        0,
        &[0],
        &rows,
        function,
        frame,
        &WindowExecutionContext {
            controls: &scarce,
            ..context
        },
    );

    // Assert
    assert_eq!(admitted.expect("admitted numeric order key"), Some((0, 0)));
    assert!(matches!(
        denied,
        Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
    ));
    assert_eq!(ample.current_query_memory_bytes(), 0);
    assert_eq!(scarce.current_query_memory_bytes(), 0);
}

#[test]
fn should_interrupt_both_numeric_range_searches_after_a_comparison() {
    // Arrange
    let keys = [Some(Numeric::from_i64(1)), Some(Numeric::from_i64(3))];
    let groups = [(0, 0), (1, 1)];
    for (position, start, end) in [
        (
            1,
            WindowFrameBound::Preceding(0),
            WindowFrameBound::UnboundedFollowing,
        ),
        (
            0,
            WindowFrameBound::UnboundedPreceding,
            WindowFrameBound::Following(0),
        ),
    ] {
        let cancellation = QueryCancellationHandle::new();
        let controls = QueryExecutionControls::with_cancellation(
            &CassieRuntimeLimits::default(),
            Instant::now(),
            cancellation.clone(),
        );
        let frame = WindowFrame {
            unit: WindowFrameUnit::Range,
            start,
            end,
            exclusion: WindowFrameExclusion::NoOthers,
            offsets: None,
        };
        let range = RangeOffsetContext {
            frame: &frame,
            direction: &SortDirection::Asc,
            controls: &controls,
        };
        let comparisons = Cell::new(0);

        // Act
        let result = range_offset_bounds(
            position,
            &groups,
            &range,
            &keys,
            decimal_boundary,
            |left, right| {
                let order = left.compare(right);
                comparisons.set(comparisons.get() + 1);
                cancellation.cancel();
                order
            },
        );

        // Assert
        assert!(matches!(
            result,
            Err(QueryError::Cassie(CassieError::QueryCanceled))
        ));
        assert_eq!(comparisons.get(), 1);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
