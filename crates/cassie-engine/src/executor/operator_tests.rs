use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::Instant;

use super::{Demand, Evaluation, Filter, Limit, Operator};
use crate::config::CassieRuntimeLimits;
use crate::executor::execution::ExecutionBreakdownDurations;
use crate::executor::typed_batch::TypedBatch;
use crate::executor::QueryError;
use crate::runtime::QueryExecutionControls;
use crate::sql::ast::{BinaryOp, Expr};
use crate::types::{DataType, Value};

/// A source that returns scripted batches and records each demand it receives.
struct Scripted {
    batches: VecDeque<TypedBatch>,
    demands: Rc<RefCell<Vec<Demand>>>,
}

impl Operator for Scripted {
    fn next_batch(&mut self, demand: Demand) -> Result<Option<TypedBatch>, QueryError> {
        self.demands.borrow_mut().push(demand);
        Ok(self.batches.pop_front())
    }

    fn add_breakdown(&self, _breakdown: &mut ExecutionBreakdownDurations) {}

    fn source_rows(&self) -> usize {
        0
    }
}

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now())
}

fn batch(controls: &QueryExecutionControls, values: &[i64]) -> TypedBatch {
    let column = values.iter().copied().map(Value::Int64).collect::<Vec<_>>();
    TypedBatch::from_columns(
        controls,
        &[("n".to_owned(), DataType::BigInt)],
        &[column],
        values.len(),
        None,
    )
    .expect("typed batch")
}

fn scripted(
    controls: &QueryExecutionControls,
    batches: &[&[i64]],
) -> (Scripted, Rc<RefCell<Vec<Demand>>>) {
    let demands = Rc::new(RefCell::new(Vec::new()));
    let source = Scripted {
        batches: batches
            .iter()
            .map(|values| batch(controls, values))
            .collect(),
        demands: Rc::clone(&demands),
    };
    (source, demands)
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
