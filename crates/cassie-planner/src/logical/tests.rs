use super::{plan, LogicalPlanError};
use cassie_sql::ast::{Expr, QueryStatement, SelectItem};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RuntimeAttachment(u8);

/// Refs #2546.
#[test]
fn should_require_standalone_owner_confirmation() {
    // Arrange
    let standalone = cassie_sql::parse_statement("ALTER TABLE items OWNER TO root")
        .expect("parse owner confirmation")
        .statement;
    let mut nested = standalone.clone();
    let QueryStatement::AlterTable(statement) = &mut nested else {
        panic!("expected ALTER TABLE statement");
    };
    statement.operation = cassie_sql::ast::AlterTableOperation::Multiple {
        operations: vec![statement.operation.clone()],
    };

    // Act
    let standalone_plan = plan(&standalone);
    let nested_plan = plan(&nested);

    // Assert
    assert!(standalone_plan.is_ok());
    assert!(matches!(nested_plan, Err(LogicalPlanError::Unsupported(_))));
}

#[test]
fn should_preserve_generic_attachment_shape_when_constructing_a_plan() {
    // Arrange
    let parsed = cassie_sql::parse_statement("SELECT (SELECT 1)").expect("parse subquery");
    let mut statement =
        cassie_sql::attachment::rebind_attachment::<RuntimeAttachment, _>(parsed.statement);
    let QueryStatement::Select(select) = &mut statement else {
        panic!("expected SELECT statement");
    };
    let SelectItem::Expr {
        expr: Expr::Subquery(subquery),
        ..
    } = &mut select.projection[0]
    else {
        panic!("expected scalar subquery projection");
    };
    subquery.outcome = Some(RuntimeAttachment(17));

    // Act
    let plan = plan(&statement).expect("construct logical plan");

    // Assert
    let SelectItem::Expr {
        expr: Expr::Subquery(subquery),
        ..
    } = &plan.projection[0]
    else {
        panic!("expected scalar subquery in logical plan");
    };
    assert_eq!(subquery.outcome, Some(RuntimeAttachment(17)));

    let serialized = serde_json::to_value(&plan).expect("serialize logical plan");
    let object = serialized.as_object().expect("plan is an object");
    for field in [
        "command",
        "source",
        "collection",
        "ctes",
        "distinct",
        "distinct_on",
        "projection",
        "filter",
        "group_by",
        "having",
        "order",
        "limit",
        "offset",
        "set",
    ] {
        assert!(
            object.contains_key(field),
            "serialized plan is missing {field}"
        );
    }
    assert!(!object.contains_key("grouping_subtotal"));
    assert!(!serialized.to_string().contains("\"outcome\""));
}

#[test]
fn should_preserve_planner_error_category_for_invalid_create_table() {
    // Arrange
    let mut parsed =
        cassie_sql::parse_statement("CREATE TABLE items (id BIGINT)").expect("parse create table");
    let QueryStatement::CreateTable(statement) = &mut parsed.statement else {
        panic!("expected CREATE TABLE statement");
    };
    statement.table = cassie_sql::ast::IdentifierPath::from_field_name("");

    // Act
    let error = plan(&parsed.statement).expect_err("empty table name is rejected");

    // Assert
    assert_eq!(
        error,
        LogicalPlanError::Planner("CREATE TABLE requires a table name".to_owned())
    );
}

#[test]
fn should_preserve_unsupported_error_category_for_invalid_access_method() {
    // Arrange
    let mut parsed = cassie_sql::parse_statement("ALTER TABLE items SET ACCESS METHOD heap")
        .expect("parse alter table");
    let QueryStatement::AlterTable(statement) = &mut parsed.statement else {
        panic!("expected ALTER TABLE statement");
    };
    statement.operation = cassie_sql::ast::AlterTableOperation::SetAccessMethod {
        access_method: "remote".to_owned(),
    };

    // Act
    let error = plan(&parsed.statement).expect_err("unknown access method is rejected");

    // Assert
    assert_eq!(
        error,
        LogicalPlanError::Unsupported("unsupported ALTER TABLE access method 'remote'".to_owned())
    );
}
