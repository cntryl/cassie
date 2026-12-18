//! A bound native expression answers each lane exactly as the interpreter does.
use super::super::bound::{self, Bound};
use super::super::{operations, Cell, ChunkVisit, TypedBatch};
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

/// Fully valid columns, so every one resolves to direct lanes: `t` repeats three
/// kinds (a dictionary), `i` and `j` are distinct integers.
fn valid_batch(controls: &QueryExecutionControls) -> TypedBatch {
    let kinds = ["revenue", "expense", "asset"];
    TypedBatch::from_columns(
        controls,
        &[
            ("i".to_owned(), DataType::Int),
            ("j".to_owned(), DataType::BigInt),
            ("t".to_owned(), DataType::Text),
        ],
        &[
            (0..40).map(|lane| Value::Int64(lane * lane - 9)).collect(),
            (0..40)
                .map(|lane| Value::Int64(lane * 3 % 17 + lane))
                .collect(),
            (0..40)
                .map(|lane| {
                    Value::String(kinds[usize::try_from(lane).expect("lane") % 3].to_owned())
                })
                .collect(),
        ],
        40,
        None,
    )
    .expect("valid columns")
}

/// Like [`valid_batch`], with every fifth `t` NULL (a NULL dictionary entry).
fn nullable_batch(controls: &QueryExecutionControls) -> TypedBatch {
    let kinds = ["revenue", "expense", "asset"];
    TypedBatch::from_columns(
        controls,
        &[
            ("i".to_owned(), DataType::Int),
            ("t".to_owned(), DataType::Text),
        ],
        &[
            (0..40).map(|lane| Value::Int64(lane * lane - 9)).collect(),
            (0..40)
                .map(|lane| {
                    if lane % 5 == 0 {
                        Value::Null
                    } else {
                        Value::String(kinds[usize::try_from(lane).expect("lane") % 3].to_owned())
                    }
                })
                .collect(),
        ],
        40,
        None,
    )
    .expect("nullable columns")
}

fn column(name: &str) -> Expr {
    Expr::Column(name.to_owned())
}

fn binary(left: Expr, op: crate::sql::ast::BinaryOp, right: Expr) -> Expr {
    Expr::Binary {
        left: Box::new(left),
        op,
        right: Box::new(right),
    }
}

fn list(values: &[&str], negated: bool) -> Expr {
    Expr::InList {
        expr: Box::new(column("t")),
        values: values
            .iter()
            .map(|value| Expr::StringLiteral((*value).to_owned()))
            .collect(),
        negated,
    }
}

#[test]
fn should_fuse_a_comparison_over_a_dictionary_column_into_a_table() {
    // Arrange
    let controls = controls();
    let batch = valid_batch(&controls);
    let prepared = operations::Prepared::default();
    let comparison = binary(
        column("t"),
        crate::sql::ast::BinaryOp::Eq,
        Expr::StringLiteral("asset".to_owned()),
    );
    let membership = list(&["asset", "revenue"], true);

    // Act
    let compared = Bound::bind(&comparison, &batch, &[], &prepared);
    let member = Bound::bind(&membership, &batch, &[], &prepared);

    // Assert
    assert!(matches!(compared, Bound::Table { .. }));
    assert!(matches!(member, Bound::Table { .. }));
}

#[test]
fn should_fuse_an_operator_over_two_leaves_into_one_node() {
    // Arrange
    let controls = controls();
    let batch = valid_batch(&controls);
    let prepared = operations::Prepared::default();
    let difference = binary(
        column("i"),
        crate::sql::ast::BinaryOp::Integer {
            operation: cassie_core::types::IntegerOperation::Sub,
            width: cassie_core::types::IntegerWidth::I64,
        },
        column("j"),
    );

    // Act
    let bound = Bound::bind(&difference, &batch, &[], &prepared);

    // Assert
    assert!(matches!(bound, Bound::Pair(_)));
}

#[test]
fn should_evaluate_fused_nodes_like_the_interpreter() {
    // Arrange
    let controls = controls();
    let batch = valid_batch(&controls);
    let text_plus_one = binary(
        column("t"),
        crate::sql::ast::BinaryOp::Integer {
            operation: cassie_core::types::IntegerOperation::Add,
            width: cassie_core::types::IntegerWidth::I32,
        },
        Expr::IntegerLiteral(1),
    );
    let mut all = expressions();
    all.extend(expressions_over_two_columns());
    all.extend([
        list(&["asset", "revenue"], false),
        list(&["asset", "revenue"], true),
        list(&["absent"], false),
        text_plus_one,
    ]);
    for expression in all {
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
fn should_keep_an_erroring_dictionary_comparison_lazy() {
    // Arrange
    let controls = controls();
    let batch = valid_batch(&controls);
    let prepared = operations::Prepared::default();
    let text_minus_one = binary(
        column("t"),
        crate::sql::ast::BinaryOp::Integer {
            operation: cassie_core::types::IntegerOperation::Sub,
            width: cassie_core::types::IntegerWidth::I32,
        },
        Expr::IntegerLiteral(1),
    );

    // Act
    let bound = Bound::bind(&text_minus_one, &batch, &[], &prepared);

    // Assert
    assert!(!matches!(bound, Bound::Table { .. }));
    assert!(bound.eval(&batch, 0).is_err());
}

#[test]
fn should_answer_a_dictionary_column_with_nulls_like_the_interpreter() {
    // Arrange
    let controls = controls();
    let batch = nullable_batch(&controls);
    let prepared = operations::Prepared::default();
    let expressions = [
        binary(
            column("t"),
            crate::sql::ast::BinaryOp::Eq,
            Expr::StringLiteral("asset".to_owned()),
        ),
        binary(
            column("t"),
            crate::sql::ast::BinaryOp::NotEq,
            Expr::StringLiteral("asset".to_owned()),
        ),
        list(&["asset", "revenue"], false),
        list(&["asset"], true),
    ];

    for expression in &expressions {
        // Act
        let bound = Bound::bind(expression, &batch, &[], &prepared);
        let fused = (0..batch.len())
            .map(|lane| bound.eval(&batch, lane).map(Cell::to_owned))
            .collect::<Result<Vec<_>, _>>()
            .expect("fused values");
        let interpreted = (0..batch.len())
            .map(|lane| {
                operations::interpreted_value(&batch, lane, expression, &[]).map(Cell::to_owned)
            })
            .collect::<Result<Vec<_>, _>>()
            .expect("interpreted values");

        // Assert
        assert!(matches!(bound, Bound::Table { .. }));
        assert_eq!(fused, interpreted);
    }
}

#[test]
fn should_read_distinct_values_built_without_a_repeat_search_like_from_values() {
    // Arrange
    let controls = controls();
    let texts = (0..200)
        .map(|lane| {
            Value::String(format!(
                "2025-{:02}-{:02}",
                lane % 12 + 1,
                lane % 28 + 1 + lane / 28
            ))
        })
        .collect::<Vec<_>>();
    let integers = (0..200).map(Value::Int64).collect::<Vec<_>>();

    // Act
    let direct_text =
        super::super::column::Column::from_distinct_values(&controls, &DataType::Text, &texts)
            .expect("text");
    let direct_integers =
        super::super::column::Column::from_distinct_values(&controls, &DataType::BigInt, &integers)
            .expect("integers");

    // Assert
    let read = |column: &super::super::column::Column| {
        (0..column.len())
            .map(|lane| column.cell(lane).map(Cell::to_owned).expect("cell"))
            .collect::<Vec<_>>()
    };
    assert_eq!(read(&direct_text), texts);
    assert_eq!(read(&direct_integers), integers);
}

fn large_batch(controls: &QueryExecutionControls, lanes: i64) -> TypedBatch {
    let kinds = ["revenue", "expense", "asset", "equity"];
    TypedBatch::from_columns(
        controls,
        &[
            ("i".to_owned(), DataType::Int),
            ("j".to_owned(), DataType::BigInt),
            ("t".to_owned(), DataType::Text),
        ],
        &[
            (0..lanes)
                .map(|lane| Value::Int64(lane * 7 % 1013 - 500))
                .collect(),
            (0..lanes)
                .map(|lane| {
                    if lane % 11 == 0 {
                        Value::Null
                    } else {
                        Value::Int64(lane * 31 % 4001 - 2000)
                    }
                })
                .collect(),
            (0..lanes)
                .map(|lane| {
                    Value::String(kinds[usize::try_from(lane).expect("lane") % 4].to_owned())
                })
                .collect(),
        ],
        usize::try_from(lanes).expect("lanes"),
        None,
    )
    .expect("large columns")
}

fn collect_chunks(
    batch: &TypedBatch,
    controls: &QueryExecutionControls,
    expression: &Expr,
) -> (Result<bool, String>, Vec<Value>, usize) {
    let mut values = Vec::new();
    let mut chunked = 0;
    let native = batch
        .visit_integer_chunks(controls, expression, &[], |visit| {
            match visit {
                ChunkVisit::Chunk {
                    values: answered,
                    valid,
                    ..
                } => {
                    for (value, valid) in answered.iter().zip(valid) {
                        if *valid {
                            chunked += 1;
                            values.push(Value::Int64(*value));
                        }
                    }
                }
                ChunkVisit::Lane(_, cell) => {
                    if !matches!(cell, Cell::Null) {
                        values.push(cell.to_owned());
                    }
                }
            }
            Ok(())
        })
        .map_err(|error| error.to_string());
    (native, values, chunked)
}

#[test]
fn should_visit_integer_chunks_like_the_interpreter() {
    // Arrange
    let controls = controls();
    let batches = [
        mixed_batch(&controls),
        valid_batch(&controls),
        large_batch(&controls, 2_600),
    ];
    let mut chunked_forms = 0;
    for batch in &batches {
        for expression in expressions() {
            let interpreted = (0..batch.len())
                .map(|lane| {
                    operations::interpreted_value(batch, lane, &expression, &[])
                        .map(Cell::to_owned)
                        .map_err(|error| error.to_string())
                })
                .collect::<Result<Vec<_>, _>>();

            // Act
            let (native, visited, chunked) = collect_chunks(batch, &controls, &expression);

            // Assert
            if let Ok(expected) = interpreted {
                let expected = expected
                    .into_iter()
                    .filter(|value| !value.is_null())
                    .collect::<Vec<_>>();
                assert_eq!(native, Ok(true), "{expression:?}");
                assert_eq!(visited, expected, "{expression:?}");
                chunked_forms += usize::from(chunked > 0);
            } else {
                assert!(native.is_err(), "{expression:?}");
            }
        }
    }
    assert!(
        chunked_forms >= 9,
        "only {chunked_forms} integer forms were answered in chunks"
    );
}

#[test]
fn should_raise_the_lane_error_when_arithmetic_overflows() {
    // Arrange
    let controls = controls();
    let batch = TypedBatch::from_columns(
        &controls,
        &[("i".to_owned(), DataType::Int)],
        &[vec![Value::Int64(1), Value::Int64(i64::from(i32::MAX))]],
        2,
        None,
    )
    .expect("columns");
    let expression = binary(
        column("i"),
        crate::sql::ast::BinaryOp::Integer {
            operation: cassie_core::types::IntegerOperation::Add,
            width: cassie_core::types::IntegerWidth::I32,
        },
        Expr::IntegerLiteral(1),
    );

    // Act
    let (native, visited, chunked) = collect_chunks(&batch, &controls, &expression);
    let interpreted = batch.visit_native(&controls, &expression, &[], |_, _| Ok(()));

    // Assert
    assert_eq!(
        native.expect_err("overflow"),
        interpreted.expect_err("overflow").to_string()
    );
    assert_eq!(visited, vec![Value::Int64(2)]);
    assert_eq!(chunked, 0);
}

#[test]
fn should_raise_the_lane_error_when_a_later_chunk_declines() {
    // Arrange
    let controls = controls();
    let values = (0..2_100)
        .map(|lane| {
            Value::Int64(if lane == 1_500 {
                i64::from(i32::MAX)
            } else {
                lane
            })
        })
        .collect::<Vec<_>>();
    let batch = TypedBatch::from_columns(
        &controls,
        &[("i".to_owned(), DataType::Int)],
        &[values],
        2_100,
        None,
    )
    .expect("columns");
    let expression = binary(
        column("i"),
        crate::sql::ast::BinaryOp::Integer {
            operation: cassie_core::types::IntegerOperation::Add,
            width: cassie_core::types::IntegerWidth::I32,
        },
        Expr::IntegerLiteral(1),
    );
    let mut native_seen = 0;

    // Act
    let (chunked_result, visited, chunked) = collect_chunks(&batch, &controls, &expression);
    let interpreted = batch.visit_native(&controls, &expression, &[], |_, _| {
        native_seen += 1;
        Ok(())
    });

    // Assert
    assert_eq!(
        chunked_result.expect_err("overflow"),
        interpreted.expect_err("overflow").to_string()
    );
    assert_eq!(visited.len(), native_seen);
    assert_eq!(visited.len(), 1_500);
    assert_eq!(chunked, 1_024);
}

#[test]
fn should_decline_a_chunk_instead_of_raising_a_guarded_division_error() {
    // Arrange
    let controls = controls();
    let divisors = [
        Value::Int64(0),
        Value::Int64(3),
        Value::Int64(-2),
        Value::Null,
    ];
    let batch = TypedBatch::from_columns(
        &controls,
        &[
            ("i".to_owned(), DataType::BigInt),
            ("j".to_owned(), DataType::BigInt),
        ],
        &[
            (0..1_500)
                .map(|lane| Value::Int64(lane * 5 - 400))
                .collect(),
            (0..1_500)
                .map(|lane| divisors[usize::try_from(lane).expect("lane") % 4].clone())
                .collect(),
        ],
        1_500,
        None,
    )
    .expect("columns");
    let guard = binary(
        column("j"),
        crate::sql::ast::BinaryOp::NotEq,
        Expr::IntegerLiteral(0),
    );
    let quotient = binary(
        column("i"),
        crate::sql::ast::BinaryOp::Integer {
            operation: cassie_core::types::IntegerOperation::Div,
            width: cassie_core::types::IntegerWidth::I64,
        },
        column("j"),
    );
    let expression = Expr::Case {
        operand: None,
        branches: vec![(guard, quotient)],
        else_expr: Some(Box::new(Expr::IntegerLiteral(0))),
    };

    // Act
    let interpreted = (0..batch.len())
        .map(|lane| {
            operations::interpreted_value(&batch, lane, &expression, &[]).map(Cell::to_owned)
        })
        .collect::<Result<Vec<_>, _>>()
        .expect("guarded division never divides by zero");
    let (native, visited, chunked) = collect_chunks(&batch, &controls, &expression);

    // Assert
    assert_eq!(native, Ok(true));
    // Eager evaluation reaches `i / 0`, so the chunk declines to the lane
    // evaluator instead of raising the error the guard prevents.
    assert_eq!(chunked, 0);
    assert_eq!(
        visited,
        interpreted
            .into_iter()
            .filter(|value| !value.is_null())
            .collect::<Vec<_>>()
    );
}
