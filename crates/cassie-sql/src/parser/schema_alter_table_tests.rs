//! The word `COLUMN` in an `ALTER TABLE` action is optional (#2173).

use crate::parser::{parse_statement, QueryStatement};

/// The parsed action of `ALTER TABLE probe {action}` as text.
fn parsed(action: &str) -> String {
    match parse_statement(&format!("ALTER TABLE probe {action}")) {
        Ok(parsed) => match parsed.statement {
            QueryStatement::AlterTable(statement) => format!("{:?}", statement.operation),
            other => format!("{other:?}"),
        },
        Err(error) => format!("refused: {error}"),
    }
}

#[test]
fn should_parse_a_column_action_alike_with_either_spelling() {
    // Arrange
    let spellings = [
        ("ADD x INT", "ADD COLUMN x INT"),
        ("ADD IF NOT EXISTS x INT", "ADD COLUMN IF NOT EXISTS x INT"),
        ("DROP x", "DROP COLUMN x"),
        (
            "DROP IF EXISTS x CASCADE",
            "DROP COLUMN IF EXISTS x CASCADE",
        ),
        ("DROP x RESTRICT", "DROP COLUMN x RESTRICT"),
        ("RENAME x TO y", "RENAME COLUMN x TO y"),
        ("RENAME \"A b\" TO c", "RENAME COLUMN \"A b\" TO c"),
        ("ALTER x SET DEFAULT 5", "ALTER COLUMN x SET DEFAULT 5"),
        (
            "ALTER \"my col\" TYPE BIGINT",
            "ALTER COLUMN \"my col\" TYPE BIGINT",
        ),
        ("ADD a INT, DROP b", "ADD COLUMN a INT, DROP COLUMN b"),
    ];

    // Act
    let parsed = spellings.map(|(bare, spelled)| (bare, parsed(bare), parsed(spelled)));

    // Assert
    for (action, bare, spelled) in parsed {
        assert_eq!(bare, spelled, "{action}");
        assert!(!bare.starts_with("refused"), "{action}: {bare}");
    }
}

#[test]
fn should_read_a_name_that_begins_like_a_clause_as_a_column_name() {
    // Arrange
    let actions = [
        ("ADD columns INT", "AddColumn { field: \"columns\""),
        (
            "ADD constraint_id INT",
            "AddColumn { field: \"constraint_id\"",
        ),
        (
            "DROP constraint_id",
            "DropColumn { field: \"constraint_id\"",
        ),
        ("DROP COLUMN cascade", "DropColumn { field: \"cascade\""),
        ("RENAME total TO sum", "RenameColumn { from: \"total\""),
        ("RENAME columnar TO k", "RenameColumn { from: \"columnar\""),
    ];

    // Act
    let parsed = actions.map(|(action, expected)| (action, parsed(action), expected));

    // Assert
    for (action, actual, expected) in parsed {
        assert!(actual.starts_with(expected), "{action}: {actual}");
    }
}

#[test]
fn should_parse_multiword_array_alter_types() {
    // Arrange
    let types = [
        "DOUBLE PRECISION[]",
        "CHARACTER VARYING(5)[]",
        "TIMESTAMP WITH TIME ZONE[]",
        "TIME WITHOUT TIME ZONE[]",
    ];

    // Act
    let results = types.map(|data_type| {
        parse_statement(&format!(
            "ALTER TABLE probe ALTER COLUMN f TYPE {data_type}"
        ))
    });

    // Assert
    for result in results {
        let parsed = result.expect("multiword array ALTER COLUMN type");
        let QueryStatement::AlterTable(statement) = parsed.statement else {
            panic!("expected ALTER TABLE");
        };
        assert!(matches!(
            statement.operation,
            crate::ast::AlterTableOperation::AlterColumnType { .. }
        ));
    }
}

#[test]
fn should_preserve_add_then_drop_column_actions_in_one_statement() {
    // Arrange
    let sql = "ALTER TABLE w ADD COLUMN c INT, DROP COLUMN c";

    // Act
    let parsed = parse_statement(sql).expect("parse combined column actions");

    // Assert
    let QueryStatement::AlterTable(statement) = parsed.statement else {
        panic!("expected ALTER TABLE");
    };
    let crate::ast::AlterTableOperation::Multiple { operations } = statement.operation else {
        panic!("expected multiple ALTER TABLE actions");
    };
    assert_eq!(operations.len(), 2);
}
