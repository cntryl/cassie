use crate::ast::{InsertSource, QueryStatement};
use crate::sql::parse_statement;

fn inserted_rows(sql: &str) -> Result<usize, String> {
    let parsed = parse_statement(sql).map_err(|error| error.to_string())?;
    let QueryStatement::Insert(insert) = parsed.statement else {
        return Err("not an INSERT".to_owned());
    };
    let InsertSource::Values(rows) = insert.source else {
        return Err("not a VALUES list".to_owned());
    };
    Ok(rows.len())
}

#[test]
fn should_skip_comments_around_every_row_of_a_values_list() {
    // Arrange
    let statements = [
        "INSERT INTO t (a) VALUES (1), (2), (3)",
        "INSERT INTO t (a) VALUES (1), -- first\n (2), (3)",
        "INSERT INTO t (a) VALUES (1) -- first\n, (2) /* , (9) */ , /* third */ (3) -- end",
        "INSERT INTO t (a) VALUES /* all */ (1),(2),\n\t(3)\n",
    ];

    // Act
    let parsed = statements.map(inserted_rows);

    // Assert
    for (sql, rows) in statements.iter().zip(parsed) {
        assert_eq!(rows, Ok(3), "{sql}");
    }
}

#[test]
fn should_reject_a_values_list_with_a_missing_row_or_comma() {
    // Arrange
    let statements = [
        "INSERT INTO t (a) VALUES (1),",
        "INSERT INTO t (a) VALUES (1), -- nothing follows",
        "INSERT INTO t (a) VALUES (1) (2)",
        "INSERT INTO t (a) VALUES (1) /* , */ (2)",
        "INSERT INTO t (a) VALUES (1),, (2)",
    ];

    // Act
    let parsed = statements.map(inserted_rows);

    // Assert
    for (sql, rows) in statements.iter().zip(parsed) {
        assert!(rows.is_err(), "{sql}: {rows:?}");
    }
}
