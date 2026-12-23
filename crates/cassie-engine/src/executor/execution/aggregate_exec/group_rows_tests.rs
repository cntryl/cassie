use std::mem::size_of;
use std::time::Instant;

use super::*;
use crate::config::CassieRuntimeLimits;
use crate::types::Value;
use cassie_runtime::CassieError;

fn controls(budget: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: budget,
            query_timeout_ms: 0,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    )
}

fn row(id: i64) -> BatchRow {
    BatchRow::new(vec![("id".into(), Value::Int64(id))])
}

#[test]
fn should_reserve_flattened_group_input_with_all_source_directories_live() {
    for shortfall in [0, 1] {
        // Arrange
        let source = || vec![vec![row(1)], vec![row(2), row(3)]];
        let held = |controls: &QueryExecutionControls| {
            let mut source = source();
            crate::executor::batch::settle(controls, &mut source, None).expect("source lease");
            source
        };
        let ample = controls(64 * 1024);
        let measured = held(&ample);
        let old = ample.current_query_memory_bytes();
        drop(measured);
        let new = 3 * size_of::<BatchRow>();
        let controls = controls(old + new - shortfall);
        let source = held(&controls);

        // Act
        let result = AggregateInput::from_batches(source, &controls);

        // Assert
        if shortfall == 0 {
            let input = result.expect("original and replacement directories fit");
            assert_eq!(input.rows.len(), 3);
            assert_eq!(input.rows[0].get("id"), Some(&Value::Int64(1)));
            assert_eq!(input.rows[2].get("id"), Some(&Value::Int64(3)));
            assert_eq!(controls.peak_query_memory_bytes(), old + new);
            assert_eq!(controls.current_query_memory_bytes(), old + new);
            drop(input);
        } else {
            assert!(matches!(
                result,
                Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
            ));
        }
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_require_overlapping_group_slots_before_growing_a_single_group() {
    for shortfall in [0, 1] {
        // Arrange
        let bytes = row(1).unleased_body_bytes().expect("payload");
        let boundary = (4 + 8) * size_of::<BatchRow>() + 5 * bytes;
        let controls = controls(boundary - shortfall);
        let mut group = GroupRows::new(&controls).expect("empty group");
        for _ in 0..4 {
            group.push(row(1), &controls).expect("initial rows fit");
        }

        // Act
        let result = group.push(row(1), &controls);

        // Assert
        if shortfall == 0 {
            result.expect("both directories fit");
            assert_eq!(group.rows.len(), 5);
            assert_eq!(group.rows.capacity(), 8);
            assert_eq!(controls.peak_query_memory_bytes(), boundary);
        } else {
            assert!(matches!(
                result,
                Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
            ));
            assert_eq!(group.rows.len(), 4);
            assert_eq!(group.rows.capacity(), 4);
            assert_eq!(
                controls.current_query_memory_bytes(),
                4 * (size_of::<BatchRow>() + bytes)
            );
        }
        drop(group);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
