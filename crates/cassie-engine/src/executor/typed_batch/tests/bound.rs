//! A bound native expression answers each lane exactly as the interpreter does.
use super::super::bound::{self, Bound};
use super::super::{operations, Cell, TypedBatch};
use super::native_scalar::{expressions, expressions_over_two_columns};
use crate::config::CassieRuntimeLimits;
use crate::runtime::QueryExecutionControls;
use crate::sql::ast::Expr;
use crate::types::{DataType, Value};
use std::time::Instant;

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now())
}

fn mixed_batch(controls: &QueryExecutionControls) -> TypedBatch {
    TypedBatch::from_columns(
        controls,
        &[
            ("i".to_owned(), DataType::Int),
            ("j".to_owned(), DataType::BigInt),
            ("t".to_owned(), DataType::Text),
        ],
        &[
            vec![
                Value::Int64(5),
                Value::Int64(-3),
                Value::Null,
                Value::Int64(0),
            ],
            vec![
                Value::Int64(2),
                Value::Null,
                Value::Int64(7),
                Value::Int64(1),
            ],
            vec![
                Value::String("revenue".to_owned()),
                Value::String("expense".to_owned()),
                Value::Null,
                Value::String("Revenue".to_owned()),
            ],
        ],
        4,
        None,
    )
    .expect("mixed columns")
}

#[test]
fn should_evaluate_a_bound_expression_like_the_interpreter() {
    // Arrange
    let controls = controls();
    let batch = mixed_batch(&controls);
    for expression in expressions() {
        // Act
        let interpreted = (0..batch.len())
            .map(|lane| {
                operations::interpreted_value(&batch, lane, &expression, &[])
                    .map(Cell::to_owned)
                    .map_err(|error| error.to_string())
            })
            .collect::<Vec<_>>();
        let mut bound = Vec::new();
        let native = batch.visit_native(&controls, &expression, &[], |_, cell| {
            bound.push(cell.to_owned());
            Ok(())
        });

        // Assert
        match native {
            Ok(true) => assert_eq!(
                bound,
                interpreted
                    .into_iter()
                    .collect::<Result<Vec<_>, _>>()
                    .expect("interpreted values")
            ),
            Ok(false) => assert!(interpreted.iter().all(Result::is_err) || bound.is_empty()),
            Err(error) => assert!(interpreted
                .iter()
                .any(|value| value.as_ref().err() == Some(&error.to_string()))),
        }
    }
}

#[test]
fn should_evaluate_two_column_expressions_like_the_interpreter() {
    // Arrange
    let controls = controls();
    let batch = TypedBatch::from_columns(
        &controls,
        &[
            ("a".to_owned(), DataType::BigInt),
            ("b".to_owned(), DataType::BigInt),
        ],
        &[
            vec![Value::Int64(1), Value::Null, Value::Int64(3)],
            vec![Value::Int64(10), Value::Int64(20), Value::Null],
        ],
        3,
        None,
    )
    .expect("integer columns");
    for expression in expressions_over_two_columns() {
        // Act
        let interpreted = (0..batch.len())
            .map(|lane| {
                operations::interpreted_value(&batch, lane, &expression, &[])
                    .map(Cell::to_owned)
                    .expect("interpreted value")
            })
            .collect::<Vec<_>>();
        let mut bound = Vec::new();
        batch
            .visit_native(&controls, &expression, &[], |_, cell| {
                bound.push(cell.to_owned());
                Ok(())
            })
            .expect("bound visit");

        // Assert
        assert_eq!(bound, interpreted);
    }
}

#[test]
fn should_fail_an_absent_column_only_when_a_lane_reads_it() {
    // Arrange
    let controls = controls();
    let batch = mixed_batch(&controls);
    let absent = Expr::Column("missing".to_owned());
    let prepared = operations::Prepared::default();

    // Act
    let bound = Bound::bind(&absent, &batch, &[], &prepared);
    let read = bound.eval(&batch, 0);

    // Assert
    assert!(read.is_err());
}

#[test]
fn should_charge_the_bound_tree_to_the_query_budget() {
    // Arrange
    let controls = controls();
    let expression = expressions().remove(3);
    let pressure = controls
        .reserve_query_memory(controls.query_memory_budget_bytes - 1)
        .expect("pressure");

    // Act
    let refused = bound::admit(&controls, &expression);

    // Assert
    assert!(matches!(
        refused.map_err(crate::app::CassieError::from),
        Err(crate::app::CassieError::ResourceLimit(_))
    ));
    drop(pressure);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_charge_no_bound_tree_to_an_empty_batch() {
    // Arrange
    let controls = controls();
    let batch = TypedBatch::from_columns(
        &controls,
        &[("a".to_owned(), DataType::BigInt)],
        &[Vec::new()],
        0,
        None,
    )
    .expect("empty column");
    let expression = Expr::Binary {
        left: Box::new(Expr::IntegerLiteral(1)),
        op: crate::sql::ast::BinaryOp::Integer {
            operation: cassie_core::types::IntegerOperation::Add,
            width: cassie_core::types::IntegerWidth::I64,
        },
        right: Box::new(Expr::IntegerLiteral(2)),
    };
    let pressure = controls
        .reserve_query_memory(
            controls.query_memory_budget_bytes - controls.current_query_memory_bytes(),
        )
        .expect("all remaining budget");

    // Act
    let visited = batch.visit_native(&controls, &expression, &[], |_, _| Ok(()));

    // Assert
    assert!(matches!(visited, Ok(true)));
    drop(pressure);
}

fn read_all(column: &super::super::column::Column) -> Vec<Result<Value, String>> {
    (0..column.len())
        .map(|lane| {
            column
                .cell(lane)
                .map(Cell::to_owned)
                .map_err(|error| error.to_string())
        })
        .collect()
}

#[test]
fn should_read_resolved_lanes_like_cells() {
    // Arrange
    let controls = controls();
    let integers = (0..32)
        .map(|lane| Value::Int64(lane * lane - 7))
        .collect::<Vec<_>>();
    let kinds = (0..32)
        .map(|lane| Value::String(["asset", "liability", "equity"][lane % 3].to_owned()))
        .collect::<Vec<_>>();
    let direct = super::super::column::Column::from_values(&controls, &DataType::BigInt, &integers)
        .expect("integers");
    let text = super::super::column::Column::from_values(&controls, &DataType::Text, &kinds)
        .expect("text");
    let positions = [31, 0, 5, 5, 17, 2, 30];
    let gathered_integers = direct
        .gather(&controls, &positions)
        .expect("gathered integers");
    let gathered_text = text.gather(&controls, &positions).expect("gathered text");

    // Act
    let columns = [direct, gathered_integers, text, gathered_text];
    let resolved = columns
        .iter()
        .map(|column| {
            column.lanes().map(|lanes| {
                (0..column.len())
                    .map(|lane| {
                        lanes
                            .cell(lane)
                            .map(Cell::to_owned)
                            .map_err(|e| e.to_string())
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect::<Vec<_>>();

    // Assert
    for (column, resolved) in columns.iter().zip(&resolved) {
        assert_eq!(resolved.as_ref(), Some(&read_all(column)));
    }
}

#[test]
fn should_not_resolve_lanes_for_columns_with_nulls() {
    // Arrange
    let controls = controls();
    let values = vec![Value::Int64(1), Value::Null, Value::Int64(3)];
    let column = super::super::column::Column::from_values(&controls, &DataType::BigInt, &values)
        .expect("integers with a NULL");

    // Act
    let lanes = column.lanes();

    // Assert
    assert!(lanes.is_none());
}

#[test]
fn should_identify_equal_cells_by_one_lane_identity() {
    // Arrange
    let controls = controls();
    let kinds = (0..32)
        .map(|lane| Value::String(["asset", "liability", "equity"][lane % 3].to_owned()))
        .collect::<Vec<_>>();
    let text = super::super::column::Column::from_values(&controls, &DataType::Text, &kinds)
        .expect("text");
    let gathered = text
        .gather(&controls, &[0, 3, 1, 4, 2, 5])
        .expect("gathered");
    let integers = (0..32)
        .map(|lane| Value::Int64(lane * lane))
        .collect::<Vec<_>>();
    let numbers =
        super::super::column::Column::from_values(&controls, &DataType::BigInt, &integers)
            .expect("integers");

    // Act
    let text_identities = gathered
        .lanes()
        .map(|lanes| (0..6).map(|lane| lanes.identity(lane)).collect::<Vec<_>>());
    let number_identities = numbers
        .lanes()
        .map(|lanes| (0..4).map(|lane| lanes.identity(lane)).collect::<Vec<_>>());

    // Assert
    let text_identities = text_identities.expect("coded lanes");
    assert_eq!(text_identities[0], text_identities[1]);
    assert_eq!(text_identities[2], text_identities[3]);
    assert_ne!(text_identities[0], text_identities[2]);
    assert_eq!(
        number_identities.expect("integer lanes"),
        [Some(0), Some(1), Some(4), Some(9)]
    );
}
