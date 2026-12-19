use std::time::Instant;

use super::WhereFilter;
use crate::config::CassieRuntimeLimits;
use crate::executor::operator::testing::scripted;
use crate::executor::operator::{Demand, Operator};
use crate::sql::ast::{BinaryOp, Expr};
use crate::types::Value;
use cassie_runtime::controls::QueryExecutionControls;

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now())
}

#[test]
fn should_keep_the_rows_of_each_input_batch_that_satisfy_the_parameterized_predicate() {
    // Arrange
    let controls = controls();
    let (source, _demands) = scripted(&controls, &[&[1, 5, 9]]);
    let predicate = Expr::Binary {
        left: Box::new(Expr::Column("n".to_owned())),
        op: BinaryOp::Gt,
        right: Box::new(Expr::Param(0)),
    };
    let params = [Value::Int64(4)];
    let mut filter = WhereFilter::new(source, Some(&predicate), &params, &controls);

    // Act
    let batch = filter
        .next_batch(Demand::up_to(256))
        .expect("batch")
        .expect("rows");

    // Assert
    let kept = (0..batch.len())
        .map(|lane| batch.cell(0, lane).expect("cell").to_owned())
        .collect::<Vec<_>>();
    assert_eq!(kept, vec![Value::Int64(5), Value::Int64(9)]);
}

#[test]
fn should_pass_the_consumer_demand_to_its_input() {
    // Arrange
    let controls = controls();
    let (source, demands) = scripted(&controls, &[&[1]]);
    let mut filter = WhereFilter::new(source, None, &[], &controls);

    // Act
    filter.next_batch(Demand::up_to(256)).expect("batch");

    // Assert
    assert_eq!(demands.borrow().as_slice(), &[Demand::up_to(256)]);
}
