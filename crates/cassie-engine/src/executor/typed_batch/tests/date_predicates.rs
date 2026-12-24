use super::super::capability::Capability;
use super::super::{capability, operations, TypedBatch};
use crate::config::CassieRuntimeLimits;
use crate::sql::ast::{BinaryOp, Expr};
use crate::types::typed::TypedValue;
use crate::types::{DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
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
        search: None,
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
        &[("d".into(), DataType::Date)],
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
        search: None,
    };
    let date = Value::Typed(TypedValue::Date(0));
    let batch = TypedBatch::from_columns(
        &controls,
        &[("d".into(), DataType::Date)],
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

fn date_cast(text: &str) -> Expr {
    Expr::Cast {
        expr: Box::new(Expr::StringLiteral(text.to_owned())),
        data_type: DataType::Date,
        source_type: None,
        identity: crate::sql::ast::CastIdentity::Scalar,
    }
}

#[test]
fn should_compare_date_columns_with_typed_date_literals_in_native_day_order() {
    // Arrange
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let functions = HashMap::new();
    let environment = super::super::scalar::Environment {
        controls: &controls,
        params: &[],
        functions: &functions,
        session: None,
        search: None,
    };
    let boundary = crate::types::extended::temporal::parse_date(
        "2025-07-01",
        crate::types::extended::temporal::default_session(),
    )
    .expect("boundary day");
    let dates = [
        Value::Typed(TypedValue::Date(boundary - 1)),
        Value::Typed(TypedValue::Date(boundary)),
        Value::Typed(TypedValue::Date(boundary + 1)),
        Value::Null,
    ];
    let batch = TypedBatch::from_columns(
        &controls,
        &[("d".into(), DataType::Date)],
        &[dates.to_vec()],
        dates.len(),
        None,
    )
    .expect("DATE values");
    let column = || Expr::Column("d".to_owned());
    let compare = |left: Expr, op: BinaryOp, right: Expr| Expr::Binary {
        left: Box::new(left),
        op,
        right: Box::new(right),
    };
    let expressions = [
        compare(column(), BinaryOp::Lt, date_cast("2025-07-01")),
        compare(column(), BinaryOp::Gte, date_cast("2025-07-01")),
        compare(column(), BinaryOp::Eq, date_cast("2025-07-01")),
        compare(date_cast("2025-07-01"), BinaryOp::Lte, column()),
        Expr::Case {
            operand: None,
            branches: vec![(
                compare(column(), BinaryOp::Lt, date_cast("2025-07-01")),
                Expr::IntegerLiteral(1),
            )],
            else_expr: Some(Box::new(Expr::IntegerLiteral(0))),
        },
    ];

    for expression in expressions {
        // Act
        let capability = capability::expression(&expression, batch.schema(), &[]);
        let projected = batch
            .project(
                &controls,
                &[crate::sql::ast::SelectItem::Expr {
                    expr: expression.clone(),
                    alias: Some("r".to_owned()),
                }],
                &[],
                &functions,
                None,
            )
            .expect("projected comparison");

        // Assert
        assert_eq!(capability, Capability::NativeTyped);
        for lane in 0..batch.len() {
            let scalar = environment
                .evaluate(&batch, lane, &expression)
                .expect("scalar DATE oracle");
            let native = projected.cell(0, lane).expect("projected lane").to_owned();
            assert_eq!(&native, scalar.get(), "{expression:?}, lane {lane}");
        }
    }
}
