//! Indexes and other stored definitions follow columns by their exact names.
use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::sql::ast::{CopyFormat, CopyStatement};
use cassie::types::Value;

const RENAMES: [(&str, &str); 5] = [
    ("Mail", "eMail"),
    ("email", "Address"),
    ("user mail", "User \"main\" mail"),
    ("a\"b", "select"),
    ("order", "Group By"),
];

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn state(fixture: &SqlFixture, sql: &str) -> &'static str {
    fixture.error(sql).sql_state()
}

fn ids(fixture: &SqlFixture, sql: &str) -> Vec<Vec<Value>> {
    fixture.rows(sql)
}

fn expression_table(label: &str, column: &str) -> SqlFixture {
    let column = quoted(column);
    sql_fixture(
        label,
        &[
            &format!("CREATE TABLE mc (id INT, {column} TEXT, note TEXT)"),
            &format!("CREATE UNIQUE INDEX mc_u ON mc (lower({column}))"),
            &format!("INSERT INTO mc (id, {column}) VALUES (1, 'A@x')"),
            &format!("INSERT INTO mc (id, {column}) VALUES (2, 'b@x')"),
        ],
    )
}

#[test]
fn should_reject_duplicates_after_renaming_a_column_used_by_an_index_expression() {
    for (current, next) in RENAMES {
        // Arrange
        let fixture = expression_table("rename-exact-expression", current);
        let column = quoted(next);
        let lookup = format!("SELECT id FROM mc WHERE lower({column}) = 'a@x' ORDER BY id");

        // Act
        let _ = fixture.rows(&format!(
            "ALTER TABLE mc RENAME COLUMN {} TO {column}",
            quoted(current)
        ));
        let inserted = state(
            &fixture,
            &format!("INSERT INTO mc (id, {column}) VALUES (3, 'a@X')"),
        );
        let updated = state(
            &fixture,
            &format!("UPDATE mc SET {column} = 'a@x' WHERE id = 2"),
        );
        let copy = CopyStatement {
            table: "mc".to_string(),
            columns: vec!["id".to_string(), next.to_string()],
            format: CopyFormat::Csv,
            header: false,
        };
        let copied = fixture
            .cassie
            .copy_from_csv_stdin(&fixture.session, &copy, b"4,a@x\n");

        // Assert
        assert_eq!(inserted, "23505", "{current}");
        assert_eq!(updated, "23505", "{current}");
        assert_eq!(
            copied.expect_err("duplicate COPY row").sql_state(),
            "23505",
            "{current}"
        );
        assert_eq!(
            ids(&fixture, &lookup),
            vec![vec![Value::Int64(1)]],
            "{current}"
        );
    }
}

#[test]
fn should_find_the_conflicting_row_through_a_renamed_expression_index() {
    for (current, next) in RENAMES {
        // Arrange
        let fixture = expression_table("rename-exact-upsert", current);
        let column = quoted(next);
        let _ = fixture.rows(&format!(
            "ALTER TABLE mc RENAME COLUMN {} TO {column}",
            quoted(current)
        ));

        // Act
        let _ = fixture.rows(&format!(
            "INSERT INTO mc (id, {column}, note) VALUES (3, 'a@x', 'seen') \
             ON CONFLICT ((lower({column}))) DO UPDATE SET note = excluded.note"
        ));

        // Assert
        assert_eq!(
            fixture.rows("SELECT id, note FROM mc WHERE note = 'seen'"),
            vec![vec![Value::Int64(1), Value::String("seen".into())]],
            "{current}"
        );
    }
}

#[test]
fn should_infer_an_expression_index_over_a_quoted_column_for_on_conflict() {
    // Arrange
    let fixture = expression_table("exact-inference", "Mail");

    // Act
    let upsert = fixture.execute(
        "INSERT INTO mc (id, \"Mail\") VALUES (3, 'a@x') \
         ON CONFLICT ((lower(\"Mail\"))) DO NOTHING",
    );

    // Assert
    assert!(upsert.is_ok(), "{upsert:?}");
    assert_eq!(
        fixture.rows("SELECT id FROM mc ORDER BY id"),
        vec![vec![Value::Int64(1)], vec![Value::Int64(2)]]
    );
}

#[test]
fn should_keep_a_partial_unique_index_enforced_after_renaming_its_condition_column() {
    for (current, next) in RENAMES {
        // Arrange
        let (current_sql, column) = (quoted(current), quoted(next));
        let fixture = sql_fixture(
            "rename-exact-predicate",
            &[
                &format!("CREATE TABLE p (id INT, k TEXT, {current_sql} TEXT)"),
                &format!("CREATE UNIQUE INDEX p_u ON p (k) WHERE {current_sql} = 'open'"),
                "INSERT INTO p VALUES (1, 'a', 'open')",
            ],
        );

        // Act
        let _ = fixture.rows(&format!(
            "ALTER TABLE p RENAME COLUMN {current_sql} TO {column}"
        ));
        let duplicate = state(&fixture, "INSERT INTO p VALUES (2, 'a', 'open')");
        let outside = fixture.execute("INSERT INTO p VALUES (3, 'a', 'closed')");

        // Assert
        assert_eq!(duplicate, "23505", "{current}");
        assert!(outside.is_ok(), "{current}: {outside:?}");
        assert_eq!(
            fixture.rows(&format!(
                "SELECT id FROM p WHERE k = 'a' AND {column} = 'open'"
            )),
            vec![vec![Value::Int64(1)]],
            "{current}"
        );
    }
}

#[test]
fn should_keep_indexes_over_an_uppercase_column_when_renaming_its_lowercase_twin() {
    // Arrange
    let fixture = sql_fixture(
        "rename-case-twin",
        &[
            "CREATE TABLE te (id INT, k TEXT, \"K\" TEXT)",
            "CREATE TABLE tp (id INT, k TEXT, \"K\" TEXT)",
            "CREATE UNIQUE INDEX te_u ON te (lower(\"K\"))",
            "CREATE UNIQUE INDEX tp_u ON tp (id) WHERE \"K\" = 'open'",
            "INSERT INTO te VALUES (1, 'x', 'open')",
            "INSERT INTO tp VALUES (1, 'x', 'open')",
        ],
    );

    // Act
    let _ = fixture.rows("ALTER TABLE te RENAME COLUMN k TO other");
    let _ = fixture.rows("ALTER TABLE tp RENAME COLUMN k TO other");
    let expression = state(&fixture, "INSERT INTO te VALUES (2, 'y', 'OPEN')");
    let predicate = state(&fixture, "INSERT INTO tp VALUES (1, 'z', 'open')");

    // Assert
    assert_eq!(expression, "23505");
    assert_eq!(predicate, "23505");
}

#[test]
fn should_drop_indexes_that_use_a_dropped_quoted_column() {
    for (current, _) in RENAMES {
        // Arrange
        let column = quoted(current);
        let fixture = sql_fixture(
            "drop-exact-column",
            &[
                &format!("CREATE TABLE dc (id INT, k TEXT, {column} TEXT)"),
                &format!("CREATE UNIQUE INDEX dc_e ON dc (lower({column}))"),
                &format!("CREATE UNIQUE INDEX dc_p ON dc (k) WHERE {column} = 'open'"),
            ],
        );

        // Act
        let _ = fixture.rows(&format!("ALTER TABLE dc DROP COLUMN {column}"));

        // Assert
        assert!(fixture.execute("DROP INDEX dc_e").is_err(), "{current}");
        assert!(fixture.execute("DROP INDEX dc_p").is_err(), "{current}");
        let _ = fixture.rows("INSERT INTO dc VALUES (1, 'a')");
        let _ = fixture.rows("INSERT INTO dc VALUES (2, 'a')");
    }
}

#[test]
fn should_keep_indexes_over_an_uppercase_column_when_dropping_its_lowercase_twin() {
    // Arrange
    let fixture = sql_fixture(
        "drop-case-twin",
        &[
            "CREATE TABLE tw (id INT, k TEXT, \"K\" TEXT)",
            "CREATE UNIQUE INDEX tw_e ON tw (lower(\"K\"))",
            "INSERT INTO tw VALUES (1, 'x', 'open')",
        ],
    );

    // Act
    let _ = fixture.rows("ALTER TABLE tw DROP COLUMN k");
    let duplicate = state(&fixture, "INSERT INTO tw VALUES (2, 'OPEN')");

    // Assert
    assert_eq!(duplicate, "23505");
}

#[test]
fn should_keep_checks_enforced_after_renaming_a_quoted_column() {
    // Arrange
    let fixture = sql_fixture(
        "rename-exact-check",
        &["CREATE TABLE ck (id INT, \"Qty\" INT CHECK (\"Qty\" > 0), \
             \"Mail\" TEXT CHECK (\"Mail\" IS DISTINCT FROM 'none'))"],
    );

    // Act
    let _ = fixture.rows("ALTER TABLE ck RENAME COLUMN \"Qty\" TO \"Count\"");
    let _ = fixture.rows("ALTER TABLE ck RENAME COLUMN \"Mail\" TO \"eMail\"");
    let number = state(&fixture, "INSERT INTO ck VALUES (1, 0, 'a')");
    let text = state(&fixture, "INSERT INTO ck VALUES (2, 1, 'none')");
    let valid = fixture.execute("INSERT INTO ck VALUES (3, 1, 'a')");

    // Assert
    assert_eq!(number, "23514");
    assert_eq!(text, "23514");
    assert!(valid.is_ok(), "{valid:?}");
}

#[test]
fn should_follow_a_rename_through_a_wildcard_view_with_case_twin_columns() {
    // Arrange
    let fixture = sql_fixture(
        "rename-twin-view",
        &[
            "CREATE TABLE tw (id INT, k TEXT, \"K\" TEXT)",
            "INSERT INTO tw VALUES (1, 'low', 'up')",
            "CREATE VIEW tw_all AS SELECT * FROM tw",
        ],
    );

    // Act
    let renamed = fixture.execute("ALTER TABLE tw RENAME COLUMN \"K\" TO x");

    // Assert
    assert!(renamed.is_ok(), "{renamed:?}");
    // The view keeps the column names it was created with.
    assert_eq!(
        fixture.rows("SELECT k, \"K\" FROM tw_all"),
        vec![vec![
            Value::String("low".into()),
            Value::String("up".into())
        ]]
    );
}

#[test]
fn should_rewrite_a_view_when_an_unquoted_column_gets_a_quoted_name() {
    // Arrange
    let fixture = sql_fixture(
        "rename-quoted-view",
        &[
            "CREATE TABLE vw (id INT, mail TEXT)",
            "INSERT INTO vw VALUES (1, 'a')",
            "CREATE VIEW vw_mail AS SELECT id, mail FROM vw",
        ],
    );

    // Act
    let renamed = fixture.execute("ALTER TABLE vw RENAME COLUMN mail TO \"eMail\"");

    // Assert
    assert!(renamed.is_ok(), "{renamed:?}");
    assert_eq!(
        fixture.rows("SELECT id FROM vw_mail"),
        vec![vec![Value::Int64(1)]]
    );
}

#[test]
fn should_keep_a_unique_expression_index_after_a_rename_inside_a_transaction() {
    // Arrange
    let fixture = expression_table("rename-exact-transaction", "Mail");

    // Act
    let _ = fixture.rows("BEGIN");
    let _ = fixture.rows("INSERT INTO mc (id, \"Mail\") VALUES (3, 'c@x')");
    let _ = fixture.rows("ALTER TABLE mc RENAME COLUMN \"Mail\" TO \"eMail\"");
    let _ = fixture.rows("COMMIT");
    let duplicate = state(&fixture, "INSERT INTO mc (id, \"eMail\") VALUES (4, 'C@x')");

    // Assert
    assert_eq!(duplicate, "23505");
}

#[test]
fn should_commit_a_staged_upsert_after_renaming_its_quoted_conflict_column() {
    // Arrange
    let fixture = sql_fixture(
        "rename-exact-intent",
        &["CREATE TABLE ci (id INT, \"Mail\" TEXT UNIQUE, note TEXT)"],
    );

    // Act
    let _ = fixture.rows("BEGIN");
    let _ = fixture.rows(
        "INSERT INTO ci VALUES (1, 'a', 'first') \
         ON CONFLICT (\"Mail\") DO UPDATE SET note = excluded.note",
    );
    let _ = fixture.rows("ALTER TABLE ci RENAME COLUMN \"Mail\" TO \"eMail\"");
    let committed = fixture.execute("COMMIT");

    // Assert
    assert!(committed.is_ok(), "{committed:?}");
    assert_eq!(
        fixture.rows("SELECT \"eMail\", note FROM ci"),
        vec![vec![
            Value::String("a".into()),
            Value::String("first".into())
        ]]
    );
}

#[test]
fn should_replay_staged_excluded_references_after_renaming_to_quoted_columns() {
    // Arrange
    let fixture = sql_fixture(
        "rename-exact-excluded",
        &[
            "CREATE TABLE ex (id INT PRIMARY KEY, \"Mail\" TEXT UNIQUE, \"Note\" TEXT)",
            "INSERT INTO ex VALUES (1, 'a', 'original')",
        ],
    );
    let _ = fixture.rows("BEGIN");
    let _ = fixture.rows(
        "INSERT INTO ex VALUES (2, 'a', 'new') ON CONFLICT (\"Mail\") DO UPDATE SET \
         id = excluded.id, \"Mail\" = excluded.\"Mail\", \"Note\" = excluded.\"Note\"",
    );
    let _ = fixture.rows("ALTER TABLE ex RENAME COLUMN \"Mail\" TO \"eMail\"");
    let _ = fixture.rows("ALTER TABLE ex RENAME COLUMN \"Note\" TO \"Memo text\"");

    // Act
    let committed = fixture.execute("COMMIT");

    // Assert
    assert!(committed.is_ok(), "{committed:?}");
    assert_eq!(
        fixture.rows("SELECT id, \"eMail\", \"Memo text\" FROM ex"),
        vec![vec![
            Value::Int64(2),
            Value::String("a".into()),
            Value::String("new".into())
        ]]
    );
}

#[test]
fn should_replay_a_staged_row_subquery_assignment_after_renaming_its_column() {
    // Arrange
    let fixture = sql_fixture(
        "rename-exact-row-subquery",
        &[
            "CREATE TABLE rs (id INT PRIMARY KEY, \"Mail\" TEXT UNIQUE, \"Note\" TEXT, tag TEXT)",
            "INSERT INTO rs VALUES (1, 'a', 'original', 'old')",
        ],
    );
    let _ = fixture.rows("BEGIN");
    let _ = fixture.rows(
        "INSERT INTO rs VALUES (2, 'a', 'new', 'new') ON CONFLICT (\"Mail\") \
         DO UPDATE SET (\"Note\", tag) = (SELECT 'x', 'y')",
    );
    let _ = fixture.rows("ALTER TABLE rs RENAME COLUMN \"Note\" TO \"Memo\"");

    // Act
    let committed = fixture.execute("COMMIT");

    // Assert
    assert!(committed.is_ok(), "{committed:?}");
    assert_eq!(
        fixture.rows("SELECT \"Memo\", tag FROM rs"),
        vec![vec![Value::String("x".into()), Value::String("y".into())]]
    );
}
