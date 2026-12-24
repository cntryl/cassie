use super::{expression_work, row_expression_work, ExpressionWork, Operand, RESULT_BYTES};
use crate::executor::batch::BatchRow;
use crate::sql::ast::{BinaryOp, Expr, FunctionCall};
use crate::types::{ColumnName, DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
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
    expression_work(
        expr,
        &|expr| {
            Ok(match expr {
                Expr::Column(_) => TREE,
                _ => Operand::default(),
            })
        },
        &|_| Ok(None),
    )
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
    let read = row_expression_work(&column("a"), &[], &row, None).expect("bound");
    let whole = row_expression_work(&column("t"), &[], &row, None).expect("bound");

    // Assert
    assert_eq!(read.result, 5 + RESULT_BYTES);
    assert_eq!(whole.result, 1_005 + RESULT_BYTES);
}

#[test]
fn should_charge_an_extraction_for_the_part_it_reads() {
    // Arrange
    let document = serde_json::json!({"wide": "x".repeat(4_000), "a": {"b": [1, "two"]}});
    let row = BatchRow::new(vec![(ColumnName::from("doc"), Value::Json(document))]);
    let limits = crate::config::CassieRuntimeLimits::default();
    let controls = QueryExecutionControls::from_limits(&limits, std::time::Instant::now());
    let params = [Value::String("a".to_owned())];
    let work = |text: &str| {
        let expr = crate::sql::parser::parse_expression(text).expect("expression");
        row_expression_work(&expr, &params, &row, Some(&controls)).expect("bound")
    };

    // Act
    let parts = [
        ("doc ->> 'a'", (1, 1), 30),
        ("doc -> $1 -> 'b' ->> 1", (3, 2), 5),
        ("doc #>> '{a,b,0}'", (1, 7), 1),
        ("doc ->> 'missing'", (1, 7), 0),
    ]
    .map(|(text, selectors, part)| (work(text), selectors, part));
    let compared = work("doc ->> 'a' = 'x' AND doc ->> 'missing' = 'y'");
    let unknown_selector = work("doc -> lower('A')");

    // Assert
    for (work, (selectors, text), part) in parts {
        assert_eq!(work.operands, selectors * RESULT_BYTES + text);
        assert_eq!(work.result, part + RESULT_BYTES);
    }
    assert!(compared.operands < 1_000, "{compared:?}");
    assert!(unknown_selector.operands > 4_000, "{unknown_selector:?}");
}

#[test]
fn should_charge_every_selector_of_an_extraction() {
    // Arrange
    let document = serde_json::json!({"wide": "x".repeat(4_000), "a": {"b": 1}});
    let row = BatchRow::new(vec![
        (ColumnName::from("doc"), Value::Json(document)),
        (ColumnName::from("k"), Value::String("k".repeat(2_000))),
    ]);
    let limits = crate::config::CassieRuntimeLimits::default();
    let controls = QueryExecutionControls::from_limits(&limits, std::time::Instant::now());
    let params = [Value::String("k".repeat(2_000))];
    let work = |text: &str| {
        let expr = crate::sql::parser::parse_expression(text).expect("expression");
        row_expression_work(&expr, &params, &row, Some(&controls)).expect("bound")
    };

    // Act
    let computed = [
        "doc -> 'missing' ->> upper(k)",
        "doc -> NULL ->> upper(k)",
        "doc -> 'missing' -> k ->> 'b'",
        "doc -> 'a' ->> k",
    ]
    .map(work);
    let constant = ["doc -> 'missing' ->> $1", "doc ->> $1", "doc -> 'a' ->> $1"].map(work);

    // Assert
    for work in computed {
        assert!(work.operands > 2_000, "{work:?}");
    }
    for work in constant {
        assert!((2_000..3_000).contains(&work.operands), "{work:?}");
    }
}
