use std::cell::Cell;
use std::collections::HashMap;
use std::time::Instant;

use super::super::{sort_rows_with_context, EvalInput};
use super::*;
use crate::config::CassieRuntimeLimits;
use crate::executor::batch::BatchRow;
use crate::sql::ast::{Expr, OrderExpr, SortDirection};
use crate::types::Value;

fn controls(budget: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_timeout_ms: 0,
            query_memory_budget_bytes: budget,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    )
}

fn row(key: i64, identity: i64) -> BatchRow {
    BatchRow::new(vec![
        ("key".into(), Value::Int64(key)),
        ("identity".into(), Value::String(format!("{identity:05}"))),
    ])
}

fn sort(
    rows: Vec<BatchRow>,
    controls: &QueryExecutionControls,
    retention: &SortRetentionContext<'_>,
) -> Result<Vec<Vec<Value>>, QueryError> {
    let order = [OrderExpr {
        expr: Expr::Column("key".into()),
        direction: SortDirection::Asc,
        nulls: None,
        position: None,
    }];
    let functions = HashMap::new();
    let eval = EvalInput {
        order: &order,
        projection: &[],
        params: &[],
        search_context: None,
        user_functions: &functions,
        session: None,
    };
    sort_rows_with_context(rows, &eval, controls, retention)
        .map(|rows| rows.into_iter().map(BatchRow::into_values).collect())
}

#[test]
fn should_order_every_input_length_by_key_then_row_text() {
    // Arrange
    for count in [0_i64, 1, 2, 3, 7, 8, 9, 33] {
        let rows = (0..count)
            .map(|position| (position * 7 % 5, position * 11 % count))
            .collect::<Vec<_>>();
        let mut expected = rows.clone();
        expected.sort_unstable();
        let controls = controls(1024 * 1024);

        // Act
        let sorted = sort(
            rows.into_iter().map(|(key, id)| row(key, id)).collect(),
            &controls,
            &SortRetentionContext::default(),
        )
        .expect("sort");

        // Assert
        let expected = expected
            .into_iter()
            .map(|(key, id)| row(key, id).into_values())
            .collect::<Vec<_>>();
        assert_eq!(sorted, expected);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_build_row_texts_only_for_rows_with_equal_keys() {
    // Arrange
    let controls = controls(1024 * 1024);
    let texts = Cell::new(0);
    let probe = |phase| {
        texts.set(texts.get() + usize::from(phase == SortRetentionPhase::TieKey));
        Ok(())
    };
    let rows = [4, 2, 9, 2, 7]
        .into_iter()
        .zip(0..)
        .map(|(key, id)| row(key, id));

    // Act
    sort(
        rows.collect(),
        &controls,
        &SortRetentionContext::with_probe(&probe),
    )
    .expect("sort");

    // Assert
    assert_eq!(texts.get(), 2);
}

#[test]
fn should_admit_the_workspace_before_building_it() {
    // Arrange
    let needed = workspace_bytes::<BatchRow>(100).expect("workspace");
    let controls = controls(needed - 1);
    let keys = Cell::new(0);
    let probe = |_| {
        keys.set(keys.get() + 1);
        Ok(())
    };

    // Act
    let result = sort(
        (0..100).map(|id| row(id, id)).collect(),
        &controls,
        &SortRetentionContext::with_probe(&probe),
    );

    // Assert
    assert!(matches!(
        result,
        Err(QueryError::Cassie(
            cassie_runtime::CassieError::ResourceLimit(_)
        ))
    ));
    assert_eq!(keys.get(), 0);
}
