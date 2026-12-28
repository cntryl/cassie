use std::collections::HashMap;
use std::time::Instant;

use super::testing::scripted;
use super::{Demand, Evaluation, Filter, Limit, Operator};
use crate::config::CassieRuntimeLimits;
use crate::executor::typed_batch::TypedBatch;
use crate::sql::ast::{BinaryOp, Expr};
use crate::types::Value;
use cassie_runtime::controls::QueryExecutionControls;

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now())
}

fn values(batch: &TypedBatch) -> Vec<Value> {
    (0..batch.len())
        .map(|lane| batch.cell(0, lane).expect("cell").to_owned())
        .collect()
}

#[test]
fn should_ask_the_source_for_the_rows_through_the_limit() {
    // Arrange
    let controls = controls();
    let (source, demands) = scripted(&controls, &[&[1, 2, 3, 4, 5, 6]]);
    let mut limit = Limit::new(source, 2, Some(3), &controls);

    // Act
    let first = limit.next_batch(Demand::up_to(100)).expect("batch");

    // Assert
    assert_eq!(
        demands.borrow().as_slice(),
        &[Demand {
            rows: 5,
            limited: true
        }]
    );
    assert_eq!(
        values(&first.expect("rows")),
        vec![Value::Int64(3), Value::Int64(4), Value::Int64(5)]
    );
}

#[test]
fn should_cap_the_source_demand_by_the_consumer_demand() {
    // Arrange
    let controls = controls();
    let (source, demands) = scripted(&controls, &[&[1, 2]]);
    let mut limit = Limit::new(source, 0, None, &controls);

    // Act
    limit.next_batch(Demand::up_to(7)).expect("batch");

    // Assert
    assert_eq!(demands.borrow().as_slice(), &[Demand::up_to(7)]);
}

#[test]
fn should_skip_offset_rows_across_batches() {
    // Arrange
    let controls = controls();
    let (source, _demands) = scripted(&controls, &[&[1, 2, 3], &[4, 5, 6]]);
    let mut limit = Limit::new(source, 4, Some(1), &controls);

    // Act
    let rows = limit.next_batch(Demand::up_to(100)).expect("batch");

    // Assert
    assert_eq!(values(&rows.expect("rows")), vec![Value::Int64(5)]);
}

#[test]
fn should_stop_pulling_once_the_limit_is_met() {
    // Arrange
    let controls = controls();
    let (source, demands) = scripted(&controls, &[&[1, 2], &[3, 4]]);
    let mut limit = Limit::new(source, 0, Some(2), &controls);
    limit.next_batch(Demand::up_to(100)).expect("first batch");

    // Act
    let next = limit.next_batch(Demand::up_to(100)).expect("end");

    // Assert
    assert!(next.is_none());
    assert_eq!(demands.borrow().len(), 1);
}

#[test]
fn should_ask_a_filtered_source_for_one_row_under_a_limit() {
    // Arrange
    let controls = controls();
    let (source, demands) = scripted(&controls, &[&[0, 1, 2]]);
    let functions = HashMap::new();
    let predicate = Expr::Binary {
        left: Box::new(Expr::Column("n".to_owned())),
        op: BinaryOp::Gt,
        right: Box::new(Expr::IntegerLiteral(0)),
    };
    let evaluation = Evaluation {
        controls: &controls,
        params: &[],
        functions: &functions,
        session: None,
    };
    let filter = Filter::new(source, &predicate, evaluation);
    let mut limit = Limit::new(filter, 0, Some(5), &controls);

    // Act
    let rows = limit.next_batch(Demand::up_to(100)).expect("batch");

    // Assert
    assert_eq!(
        demands.borrow().as_slice(),
        &[Demand {
            rows: 1,
            limited: true
        }]
    );
    assert_eq!(
        values(&rows.expect("rows")),
        vec![Value::Int64(1), Value::Int64(2)]
    );
}

#[test]
fn should_not_pull_from_the_source_under_a_zero_limit() {
    // Arrange
    let controls = controls();
    let (source, demands) = scripted(&controls, &[&[1, 2]]);
    let mut limit = Limit::new(source, 3, Some(0), &controls);

    // Act
    let rows = limit.next_batch(Demand::up_to(100)).expect("end");

    // Assert
    assert!(rows.is_none());
    assert!(demands.borrow().is_empty());
}

#[test]
fn should_read_unbounded_offset_rows_without_a_limit() {
    // Arrange
    let controls = controls();
    let (source, demands) = scripted(&controls, &[&[1, 2, 3]]);
    let mut limit = Limit::new(source, 2, None, &controls);

    // Act
    let rows = limit.next_batch(Demand::up_to(9)).expect("batch");

    // Assert
    assert_eq!(demands.borrow().as_slice(), &[Demand::up_to(9)]);
    assert_eq!(values(&rows.expect("rows")), vec![Value::Int64(3)]);
}

/// Refs #1851
#[test]
fn should_resume_each_matching_dimension_lane_given_changing_demand() {
    use super::InnerJoin;
    use crate::executor::typed_batch::join::HashJoinBuild;
    use crate::sql::numeric_comparison::NumericComparisonDomain;
    use crate::types::DataType;

    // Arrange
    let controls = controls();
    let (source, demands) = scripted(&controls, &[&[], &[3, 1, 2], &[1]]);
    let dimension = TypedBatch::from_columns(
        &controls,
        &[
            ("k".into(), DataType::BigInt),
            ("v".into(), DataType::BigInt),
        ],
        &[
            vec![
                Value::Int64(1),
                Value::Null,
                Value::Int64(1),
                Value::Int64(1),
                Value::Int64(2),
            ],
            vec![
                Value::Int64(4),
                Value::Int64(5),
                Value::Int64(6),
                Value::Int64(7),
                Value::Int64(8),
            ],
        ],
        5,
        None,
    )
    .unwrap();
    let build = HashJoinBuild::new(
        &controls,
        &dimension,
        0,
        NumericComparisonDomain::Exact,
        false,
        |_| Ok(()),
    )
    .unwrap();
    let mut join = InnerJoin::new(source, &build, "n");

    // Act
    let mut payloads = Vec::new();
    for count in [1, 0, 2, 1, 3] {
        let next = join.next_batch(Demand::up_to(count)).unwrap();
        if count == 0 {
            assert!(next.is_none());
        } else {
            let batch = next.unwrap();
            assert!(batch.len() <= count);
            payloads.extend((0..batch.len()).map(|lane| batch.value(2, lane).unwrap()));
        }
    }

    // Assert
    assert_eq!(payloads, [4, 6, 7, 8, 4, 6, 7].map(Value::Int64));
    assert!(join.next_batch(Demand::up_to(1)).unwrap().is_none());
    assert_eq!(demands.borrow().len(), 4);
    drop(join);
    drop(build);
    drop(dimension);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #1851
#[test]
fn should_release_resumed_join_state_given_cancellation_or_refusal() {
    use super::{testing::batch, InnerJoin};
    use crate::executor::typed_batch::join::HashJoinBuild;
    use crate::sql::numeric_comparison::NumericComparisonDomain;
    use cassie_runtime::controls::QueryCancellationHandle;
    use cassie_runtime::CassieError;

    // Arrange
    let run = |budget, cancel| {
        let cancellation = QueryCancellationHandle::new();
        let controls = QueryExecutionControls::with_cancellation(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: budget,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
            cancellation.clone(),
        );
        let (source, _) = scripted(&controls, &[&[1]]);
        let right = batch(&controls, &[1, 1, 1]);
        let build = HashJoinBuild::new(
            &controls,
            &right,
            0,
            NumericComparisonDomain::Exact,
            false,
            |_| Ok(()),
        )
        .unwrap();
        let mut join = InnerJoin::new(source, &build, "n");
        drop(join.next_batch(Demand::up_to(1)).unwrap().unwrap());
        let pressure = controls.reserve_query_memory(4096).unwrap();
        if cancel {
            cancellation.cancel();
        }
        let result = join
            .next_batch(Demand::up_to(2))
            .map(|output| output.map(|batch| batch.len()))
            .map_err(CassieError::from);
        let peak = controls.peak_query_memory_bytes();
        drop(pressure);
        drop(join);
        drop(build);
        drop(right);
        assert_eq!(controls.current_query_memory_bytes(), 0);
        (peak, result)
    };
    let (peak, baseline) = run(1024 * 1024, false);
    assert_eq!(baseline.unwrap(), Some(2));

    // Act
    let (_, refused) = run(peak - 1, false);
    let (_, sufficient) = run(peak, false);
    let (_, canceled) = run(peak, true);

    // Assert
    assert!(matches!(refused, Err(CassieError::ResourceLimit(_))));
    assert_eq!(sufficient.unwrap(), Some(2));
    assert!(matches!(canceled, Err(CassieError::QueryCanceled)));
}
