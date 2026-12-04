use crate::parser::{parse_statement, AlterTableOperation, QueryStatement, SqlErrorKind};

#[test]
fn should_parse_each_rename_column_operand_with_its_identifier_spelling() {
    // Arrange
    let cases = [
        (
            r#"ALTER TABLE probe RENAME COLUMN LABEL TO "Event Label""#,
            "label",
            "Event Label",
        ),
        (
            r#"ALTER TABLE probe RENAME COLUMN "Event TO ""Label""" TO "Next ""Label""""#,
            r#""Event TO ""Label""""#,
            "Next \"Label\"",
        ),
        (
            "ALTER TABLE probe RENAME COLUMN case TO updated",
            "case",
            "updated",
        ),
        (
            "ALTER TABLE probe RENAME COLUMN to TO updated",
            "to",
            "updated",
        ),
    ];

    // Act
    let parsed = cases.map(|(sql, _, _)| parse_statement(sql));

    // Assert
    for (statement, (sql, expected_from, expected_to)) in parsed.into_iter().zip(cases) {
        let statement = statement.unwrap_or_else(|error| panic!("{sql}: {error}"));
        let QueryStatement::AlterTable(table) = statement.statement else {
            panic!("expected ALTER TABLE for {sql}");
        };
        let AlterTableOperation::RenameColumn { from, to } = table.operation else {
            panic!("expected RENAME COLUMN for {sql}");
        };
        assert_eq!(from, expected_from);
        assert_eq!(to, expected_to);
    }
}

#[test]
fn should_reject_invalid_rename_column_operands() {
    // Arrange
    let trimmed_prefix = "a".repeat(crate::identifier_text::IDENTIFIER_BYTES - 1);
    let truncated_source = format!(r#""{trimmed_prefix} suffix" TO updated"#);
    let truncated_target = format!(r#"old TO "{trimmed_prefix} suffix""#);
    let operands = [
        r#"TO "new name""#,
        "old TO",
        r#""" TO "new name""#,
        r#"old TO """#,
        r#""  " TO "new name""#,
        r#"old TO "  ""#,
        r#"" old name" TO "new name""#,
        r#"old TO "new name ""#,
        r#"old extra TO "new name""#,
        r#""old name" extra TO "new name""#,
        r#""old name" TO new extra"#,
        r#""old name" TO "new name" extra"#,
        r#"probe.old TO "new name""#,
        r#""old name" TO probe.new"#,
        r#""old TO name" new"#,
        "old TO!updated",
        "old TO=updated",
        "old TO'updated'",
        &truncated_source,
        &truncated_target,
    ];

    // Act
    let parsed = operands
        .map(|operands| parse_statement(&format!("ALTER TABLE probe RENAME COLUMN {operands}")));

    // Assert
    for (outcome, operands) in parsed.into_iter().zip(operands) {
        let error = outcome.expect_err(operands);
        assert_eq!(error.kind(), SqlErrorKind::Syntax, "{operands}: {error}");
    }
}
