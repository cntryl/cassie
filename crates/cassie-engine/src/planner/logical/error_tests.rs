use crate::planner::logical::plan;
use crate::sql::ast::QueryStatement;
use crate::sql::binder::BoundStatement;
use cassie_runtime::CassieError;

#[test]
fn should_map_planner_error_to_the_existing_query_diagnostic_variant() {
    // Arrange
    let mut statement = crate::sql::parser::parse_statement("CREATE TABLE items (id BIGINT)")
        .expect("parse create table");
    let QueryStatement::CreateTable(create) = &mut statement.statement else {
        panic!("expected CREATE TABLE statement");
    };
    create.table = crate::sql::ast::IdentifierPath::from_field_name("");
    let bound = BoundStatement {
        statement,
        indexes: Vec::new(),
    };

    // Act
    let error = plan(&bound).expect_err("empty table name is rejected");

    // Assert
    assert!(matches!(
        error,
        CassieError::Planner(message)
            if message == "CREATE TABLE requires a table name"
    ));
}

#[test]
fn should_map_unsupported_error_to_the_existing_query_diagnostic_variant() {
    // Arrange
    let mut statement =
        crate::sql::parser::parse_statement("ALTER TABLE items SET ACCESS METHOD heap")
            .expect("parse alter table");
    let QueryStatement::AlterTable(alter) = &mut statement.statement else {
        panic!("expected ALTER TABLE statement");
    };
    alter.operation = crate::sql::ast::AlterTableOperation::SetAccessMethod {
        access_method: "remote".to_owned(),
    };
    let bound = BoundStatement {
        statement,
        indexes: Vec::new(),
    };

    // Act
    let error = plan(&bound).expect_err("unknown access method is rejected");

    // Assert
    assert!(matches!(
        error,
        CassieError::Unsupported(message)
            if message == "unsupported ALTER TABLE access method 'remote'"
    ));
}
