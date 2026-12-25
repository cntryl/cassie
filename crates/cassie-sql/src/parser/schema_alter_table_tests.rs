//! The word `COLUMN` in an `ALTER TABLE` action is optional (#2173).

use crate::parser::{parse_statement, QueryStatement, SqlErrorKind};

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
fn should_parse_the_new_name_of_a_constraint() {
    // Arrange
    let actions = [
        ("RENAME CONSTRAINT Old TO nEw", "old", "new"),
        ("rename constraint \"A b\" to \"c.D\"", "A b", "c.D"),
        ("RENAME CONSTRAINT total TO tomorrow", "total", "tomorrow"),
    ];

    // Act
    let parsed = actions.map(|(action, from, to)| {
        let expected = format!("RenameConstraint {{ from: {from:?}, to: {to:?} }}");
        (action, parsed(action), expected)
    });

    // Assert
    for (action, actual, expected) in parsed {
        assert_eq!(actual, expected, "{action}");
    }
}

#[test]
fn should_refuse_a_constraint_rename_with_another_shape() {
    // Arrange
    let actions = [
        "RENAME CONSTRAINT a",
        "RENAME CONSTRAINT a b",
        "RENAME CONSTRAINT a TO",
        "RENAME CONSTRAINT TO b",
        "RENAME CONSTRAINT a TO b c",
        "RENAME CONSTRAINT a TO b.c",
        "RENAME CONSTRAINT \"a\".x TO b",
        "RENAME CONSTRAINT a TO (b)",
        "RENAME CONSTRAINT a TO b, ADD x INT",
    ];

    // Act
    let kinds = actions.map(|action| {
        parse_statement(&format!("ALTER TABLE probe {action}"))
            .err()
            .map(|error| (action, error.kind()))
    });

    // Assert
    assert_eq!(
        kinds,
        actions.map(|action| Some((action, SqlErrorKind::Syntax)))
    );
}

#[test]
fn should_leave_the_name_of_an_unnamed_constraint_open() {
    // Arrange
    let actions = [
        "ADD UNIQUE (a, b)",
        "ADD CHECK (a > 0)",
        "ADD FOREIGN KEY (a) REFERENCES p (id)",
    ];

    // Act
    let parsed = actions.map(parsed);

    // Assert
    for (action, actual) in actions.iter().zip(parsed) {
        assert!(actual.starts_with("AddConstraint"), "{action}: {actual}");
        for name in ["unique_name", "check_name", "foreign_key_name"] {
            assert!(
                actual.contains(&format!("{name}: None")),
                "{action}: {actual}"
            );
        }
    }
}
