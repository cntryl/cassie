//! Operator memory nodes share their operator's controls instead of copying them.
use std::sync::Arc;

use super::*;
use crate::config::CassieRuntimeLimits;
use crate::types::Value;

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), std::time::Instant::now())
}

#[test]
fn should_share_one_controls_handle_across_attached_rows_and_merges() {
    // Arrange
    let shared = Arc::new(controls());
    let reservation = Arc::new(shared.reserve_query_memory(64).expect("reservation"));
    let mut rows = (0..3)
        .map(|value| BatchRow::new(vec![("n".to_owned(), Value::Int64(value))]))
        .collect::<Vec<_>>();

    // Act
    for row in &mut rows {
        row.attach_operator_memory_shared(&shared, Arc::clone(&reservation))
            .expect("attach");
    }
    let merged = OperatorMemory::merge(rows[0].operator_memory(), rows[1].operator_memory())
        .expect("merge")
        .expect("merged node");

    // Assert
    assert_eq!(Arc::strong_count(&shared), 1 + rows.len() + 1);
    assert!(Arc::ptr_eq(&merged.controls, &shared));
}
