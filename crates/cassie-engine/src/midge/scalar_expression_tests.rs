use super::*;

fn schema(data_type: DataType) -> RowSchema {
    RowSchema::from_schema(&Schema {
        fields: vec![FieldSchema {
            name: "Value".to_owned(),
            data_type,
            nullable: true,
        }],
    })
}

fn stored(sql: &str) -> String {
    let expression = crate::sql::parser::parse_expression(sql).expect("an expression");
    serde_json::to_string(&exact_name(&expression)).expect("a stored expression")
}

/// Stored expressions name a column without the quotes of the statement.
fn exact_name(expression: &Expr) -> Expr {
    match expression {
        Expr::Column(_) => Expr::Column("Value".to_owned()),
        _ => expression.map_children(exact_name),
    }
}

fn evaluate(
    sql: &str,
    data_type: DataType,
    payload: &serde_json::Value,
) -> Result<Value, CassieError> {
    let schema = schema(data_type);
    let row = StoredRow {
        payload,
        schema: &schema,
    };
    evaluate_expression("value_idx", &stored(sql), row, None, None)
}

#[test]
fn should_read_an_element_of_a_stored_array() {
    // Arrange
    let payload = serde_json::json!({"Value": ["a", "b"]});

    // Act
    let element = evaluate(
        r#""Value"[2]"#,
        DataType::Array(Box::new(DataType::Text)),
        &payload,
    );

    // Assert
    assert_eq!(element.expect("an element"), Value::String("b".to_owned()));
}

#[test]
fn should_read_a_column_without_a_stored_value_as_null() {
    // Arrange
    let payload = serde_json::json!({});

    // Act
    let is_null = evaluate(r#""Value" IS NULL"#, DataType::Jsonb, &payload);

    // Assert
    assert_eq!(is_null.expect("a condition"), Value::Bool(true));
}

#[test]
fn should_refuse_an_expression_over_a_column_that_does_not_exist() {
    // Arrange
    let schema = schema(DataType::Text);
    let payload = serde_json::json!({"Value": "a"});
    let row = StoredRow {
        payload: &payload,
        schema: &schema,
    };
    let gone: Expr = Expr::IsNull {
        expr: Box::new(Expr::Column("gone".to_owned())),
        negated: false,
    };
    let gone = serde_json::to_string(&gone).expect("a stored expression");

    // Act
    let result = evaluate_expression("value_idx", &gone, row, None, None);

    // Assert
    assert!(matches!(result, Err(CassieError::UndefinedColumn(name)) if name == "gone"));
}

#[test]
fn should_report_a_stored_value_that_does_not_match_its_type() {
    // Arrange
    let payload = serde_json::json!({"Value": "not an array"});

    // Act
    let result = evaluate(
        r#""Value"[1]"#,
        DataType::Array(Box::new(DataType::Int)),
        &payload,
    );

    // Assert
    assert!(result.is_err());
}
