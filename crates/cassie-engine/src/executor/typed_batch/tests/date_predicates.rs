use super::super::capability::Capability;
use super::super::{capability, operations, TypedBatch};
use crate::config::CassieRuntimeLimits;
use crate::runtime::QueryExecutionControls;
use crate::sql::ast::{BinaryOp, Expr};
use crate::types::typed::TypedValue;
use crate::types::{DataType, Value};
use std::collections::HashMap;
use std::time::Instant;

#[test]
fn should_compare_date_parameters_with_native_day_order() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let functions = HashMap::new();
    let params = [Value::Typed(TypedValue::Date(0))];
    let environment = super::super::scalar::Environment {
        controls: &controls,
        params: &params,
        functions: &functions,
        session: None,
    };
    let dates = [
        Value::Typed(TypedValue::Date(i32::MIN)),
        Value::Typed(TypedValue::Date(-1)),
        Value::Typed(TypedValue::Date(0)),
        Value::Typed(TypedValue::Date(1)),
        Value::Typed(TypedValue::Date(i32::MAX)),
        Value::Null,
    ];
    let batch = TypedBatch::from_columns(
        &controls,
        &[("d".to_owned(), DataType::Date)],
        &[dates.to_vec()],
        dates.len(),
        None,
    )
    .expect("DATE values");
    let operators = [
        BinaryOp::Eq,
        BinaryOp::NotEq,
        BinaryOp::IsDistinctFrom,
        BinaryOp::IsNotDistinctFrom,
        BinaryOp::Lt,
        BinaryOp::Lte,
        BinaryOp::Gt,
        BinaryOp::Gte,
    ];

    // Act
    for op in operators {
        let expression = Expr::Binary {
            left: Box::new(Expr::Column("d".to_owned())),
            op,
            right: Box::new(Expr::Param(0)),
        };
        let capability = capability::expression(&expression, batch.schema(), &params);
        for lane in 0..batch.len() {
            let scalar = environment
                .evaluate(&batch, lane, &expression)
                .expect("scalar DATE oracle");
            let native = operations::native_value(&batch, lane, &expression, &params)
                .expect("native DATE comparison")
                .to_owned();
            // Assert
            assert_eq!(capability, Capability::NativeTyped);
            assert_eq!(
                &native,
                scalar.get(),
                "operator {expression:?}, lane {lane}"
            );
        }
    }
}

#[test]
fn should_keep_mixed_date_timestamp_comparison_on_scalar_fallback() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let functions = HashMap::new();
    let params = [Value::Typed(TypedValue::Timestamp(0))];
    let environment = super::super::scalar::Environment {
        controls: &controls,
        params: &params,
        functions: &functions,
        session: None,
    };
    let date = Value::Typed(TypedValue::Date(0));
    let batch = TypedBatch::from_columns(
        &controls,
        &[("d".to_owned(), DataType::Date)],
        &[vec![date]],
        1,
        None,
    )
    .expect("DATE value");
    let expression = Expr::Binary {
        left: Box::new(Expr::Column("d".to_owned())),
        op: BinaryOp::Eq,
        right: Box::new(Expr::Param(0)),
    };

    // Act
    let capability = capability::expression(&expression, batch.schema(), &params);
    let result = environment
        .evaluate(&batch, 0, &expression)
        .expect("existing scalar temporal coercion");

    // Assert
    assert_eq!(capability, Capability::BoundedScalarExpression);
    assert_eq!(result.get(), &Value::Bool(true));
}
