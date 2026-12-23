use super::{rename_column, ConflictSource};
use crate::sql::ast::{InsertConflictAction, QueryStatement};
use crate::sql::{parse_statement, ColumnIdentifierPath};
use cassie_catalog::CollectionSchema;

/// Binding stores the written columns under their exact names.
fn bind_column(column: &mut String) {
    let exact = ColumnIdentifierPath::parse(column)
        .expect("column reference")
        .final_name()
        .to_owned();
    *column = exact;
}

fn staged_source(sql: &str) -> ConflictSource {
    let QueryStatement::Insert(mut statement) = parse_statement(sql).expect("upsert").statement
    else {
        panic!("insert expected");
    };
    let conflict = statement.on_conflict.as_mut().expect("conflict clause");
    conflict.target_fields.iter_mut().for_each(bind_column);
    for assignment in &mut conflict.update_row_subqueries {
        assignment.columns.iter_mut().for_each(bind_column);
    }
    if let InsertConflictAction::DoUpdate { assignments, .. } = &mut conflict.action {
        for (column, _) in assignments {
            bind_column(column);
        }
    }
    ConflictSource {
        statement,
        params: Vec::new(),
        user_functions: std::collections::HashMap::new(),
        schema: CollectionSchema {
            collection: "rs".to_owned(),
            fields: Vec::new(),
        },
    }
}

#[test]
fn should_follow_a_column_rename_in_staged_row_subquery_targets() {
    // Arrange
    let mut source = staged_source(
        "INSERT INTO rs VALUES (1) ON CONFLICT (\"Mail\") DO UPDATE SET \
         (\"Note\", tag) = (SELECT 'x', 'y'), \"Mail\" = excluded.\"Mail\"",
    );

    // Act
    rename_column(&mut source, "\"Note\"", "Memo");
    rename_column(&mut source, "\"Mail\"", "eMail");

    // Assert
    let conflict = source.statement.on_conflict.expect("conflict clause");
    assert_eq!(conflict.update_row_subqueries[0].columns, ["Memo", "tag"]);
    assert_eq!(conflict.target_fields, ["eMail"]);
    let InsertConflictAction::DoUpdate { assignments, .. } = conflict.action else {
        panic!("update expected");
    };
    assert!(assignments.iter().any(|(column, _)| column == "eMail"));
    assert!(!assignments
        .iter()
        .any(|(column, _)| column == "Mail" || column == "Note"));
}
