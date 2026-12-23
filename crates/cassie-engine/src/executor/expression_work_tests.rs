use super::{expression_work, row_expression_work, ExpressionWork, Operand, RESULT_BYTES};
use crate::executor::batch::BatchRow;
use crate::sql::ast::{BinaryOp, Expr, FunctionCall};
use crate::types::{ColumnName, DataType, Value};
use std::sync::Arc;

const TREE: Operand = Operand {
    text: 10,
    value: 100,
};

fn column(name: &str) -> Expr {
    Expr::Column(name.to_owned())
}

fn concat(left: Expr, right: Expr) -> Expr {
    Expr::Binary {
        left: Box::new(left),
        op: BinaryOp::Concat,
        right: Box::new(right),
    }
}

fn tree_work(expr: &Expr) -> ExpressionWork {
    expression_work(expr, &|expr| {
        Ok(match expr {
            Expr::Column(_) => TREE,
            _ => Operand::default(),
        })
    })
    .expect("bound")
}

fn row() -> BatchRow {
    BatchRow::from_projected_values(vec![
        (ColumnName::from("a"), Value::String("[1,2]".to_owned())),
        (ColumnName::from("b"), Value::String("x".repeat(1_000))),
    ])
    .with_optional_data_types(Some(Arc::new(vec![DataType::Text; 2])))
}

#[test]
fn should_charge_an_operator_for_the_text_of_its_operands() {
    // Arrange
    let expr = concat(column("a"), column("a"));

    // Act
    let work = tree_work(&expr);

    // Assert
    assert_eq!(work.operands, 2 * (TREE.text + RESULT_BYTES));
    assert_eq!(work.result, 2 * (TREE.text + RESULT_BYTES) + RESULT_BYTES);
}

#[test]
fn should_charge_a_function_for_the_trees_of_its_operands() {
    // Arrange
    let expr = Expr::Function(Box::new(FunctionCall {
        name: "jsonb_pretty".to_owned(),
        args: vec![column("a")],
        ..FunctionCall::default()
    }));

    // Act
    let work = tree_work(&expr);

    // Assert
    assert_eq!(work.operands, TREE.value + RESULT_BYTES);
    assert_eq!(work.result, TREE.value + 2 * RESULT_BYTES);
}

#[test]
fn should_leave_out_columns_the_expression_does_not_read() {
    // Arrange
    let row = row();

    // Act
    let read = row_expression_work(&column("a"), &[], &row).expect("bound");
    let whole = row_expression_work(&column("t"), &[], &row).expect("bound");

    // Assert
    assert_eq!(read.result, 5 + RESULT_BYTES);
    assert_eq!(whole.result, 1_005 + RESULT_BYTES);
}
