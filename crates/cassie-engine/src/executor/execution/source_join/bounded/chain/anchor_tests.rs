use std::time::Instant;

use super::anchor::{restore_order, DIRECT_SORT_LIMIT};
use crate::config::CassieRuntimeLimits;
use cassie_runtime::controls::QueryExecutionControls;

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now())
}

fn descending(count: usize) -> Vec<String> {
    (0..count).rev().map(|id| format!("row-{id:08}")).collect()
}

fn is_lexical(ids: &[String]) -> bool {
    ids.windows(2).all(|pair| pair[0] <= pair[1])
}

#[test]
fn should_restore_lexical_order_for_a_set_the_direct_sort_takes() {
    // Arrange
    let controls = controls();
    let mut ids = descending(DIRECT_SORT_LIMIT);

    // Act
    restore_order(&mut ids, &controls).expect("order");

    // Assert
    assert_eq!(ids.len(), DIRECT_SORT_LIMIT);
    assert!(is_lexical(&ids));
}

#[test]
fn should_restore_lexical_order_for_a_set_only_the_interruptible_sort_takes() {
    // Arrange
    let controls = controls();
    let mut ids = descending(DIRECT_SORT_LIMIT + 1);

    // Act
    restore_order(&mut ids, &controls).expect("order");

    // Assert
    assert_eq!(ids.len(), DIRECT_SORT_LIMIT + 1);
    assert!(is_lexical(&ids));
}
