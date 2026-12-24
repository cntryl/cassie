//! A foreign key is checked against the types that the whole statement leaves
//! behind, whatever the order of its actions (#2218). The expected results are
//! those of PostgreSQL 18.6.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

/// A table with a key column and a column that can reference it.
const TABLE: [&str; 2] = [
    "CREATE TABLE p (id INT PRIMARY KEY, up BIGINT)",
    "INSERT INTO p VALUES (1, NULL), (2, 1)",
];
const ID_TO_TEXT: &str = "ALTER COLUMN id TYPE TEXT USING id::text";
const UP_TO_TEXT: &str = "ALTER COLUMN up TYPE TEXT USING up::text";
const KEY: &str = "ADD CONSTRAINT p_up FOREIGN KEY (up) REFERENCES p (id)";

/// `"ok"`, or the SQLSTATE that `sql` fails with.
fn outcome(fixture: &SqlFixture, sql: &str) -> String {
    match fixture.execute(sql) {
        Ok(_) => "ok".to_owned(),
        Err(error) => error.sql_state().to_owned(),
    }
}

fn outcomes(fixture: &SqlFixture, statements: &[&str]) -> Vec<String> {
    statements.iter().map(|sql| outcome(fixture, sql)).collect()
}

#[test]
fn should_check_a_new_key_against_the_types_that_its_statement_leaves() {
    // Arrange
    let orders = [
        [ID_TO_TEXT, UP_TO_TEXT, KEY],
        [KEY, ID_TO_TEXT, UP_TO_TEXT],
        [ID_TO_TEXT, KEY, UP_TO_TEXT],
    ];

    // Act
    let results = orders.map(|actions| {
        let fixture = sql_fixture("statement-key-types", &TABLE);
        outcomes(
            &fixture,
            &[
                &format!("ALTER TABLE p {}", actions.join(", ")),
                "INSERT INTO p VALUES ('3', '9')",
                "INSERT INTO p VALUES ('3', '1')",
            ],
        )
    });

    // Assert
    for (result, actions) in results.iter().zip(orders) {
        assert_eq!(result, &["ok", "23503", "ok"], "{actions:?}");
    }
}

#[test]
fn should_convert_a_key_column_before_its_new_key_is_checked() {
    // Arrange
    let fixture = sql_fixture(
        "statement-key-conversion",
        &[
            "CREATE TABLE r (id INT PRIMARY KEY)",
            "CREATE TABLE c (up TEXT)",
            "INSERT INTO r VALUES (1)",
            "INSERT INTO c VALUES ('1')",
        ],
    );

    // Act
    let results = outcomes(
        &fixture,
        &[
            "ALTER TABLE c ADD CONSTRAINT c_up FOREIGN KEY (up) REFERENCES r (id), \
             ALTER COLUMN up TYPE BIGINT USING up::bigint",
            "INSERT INTO c VALUES (9)",
        ],
    );

    // Assert
    assert_eq!(results, ["ok", "23503"]);
}

#[test]
fn should_add_a_referencing_column_beside_a_change_of_the_key_type() {
    // Arrange
    const COLUMN: &str = "ADD COLUMN boss TEXT REFERENCES p (id)";
    let orders = [[COLUMN, ID_TO_TEXT], [ID_TO_TEXT, COLUMN]];

    // Act
    let results = orders.map(|actions| {
        let fixture = sql_fixture("statement-key-column", &TABLE);
        outcomes(
            &fixture,
            &[
                &format!("ALTER TABLE p {}", actions.join(", ")),
                "INSERT INTO p VALUES ('3', NULL, '9')",
                "INSERT INTO p VALUES ('3', NULL, '1')",
            ],
        )
    });

    // Assert
    for (result, actions) in results.iter().zip(orders) {
        assert_eq!(result, &["ok", "23503", "ok"], "{actions:?}");
    }
}

#[test]
fn should_refuse_a_key_between_the_types_that_a_statement_leaves() {
    // Arrange
    let statements = [
        format!("ALTER TABLE p {ID_TO_TEXT}, {KEY}"),
        format!("ALTER TABLE p {KEY}, {ID_TO_TEXT}"),
        format!("ALTER TABLE p ADD COLUMN boss INT REFERENCES p (id), {ID_TO_TEXT}"),
    ];
    let column_type = "SELECT data_type FROM information_schema.columns \
                       WHERE table_name = 'p' AND column_name = 'id'";

    // Act
    let results = statements.map(|statement| {
        let fixture = sql_fixture("statement-key-refused", &TABLE);
        let before = fixture.rows(column_type);
        let refused = outcome(&fixture, &statement);
        (statement, refused, fixture.rows(column_type) == before)
    });

    // Assert
    for (statement, refused, unchanged) in results {
        assert_eq!(
            (refused.as_str(), unchanged),
            ("42804", true),
            "{statement}"
        );
    }
}

#[test]
fn should_ignore_a_key_that_the_statement_drops_when_types_change() {
    // Arrange
    const DROP: &str = "DROP CONSTRAINT p_up_foreign_key";
    let statements = [
        format!("ALTER TABLE p {DROP}, {UP_TO_TEXT}"),
        format!("ALTER TABLE p {UP_TO_TEXT}, {DROP}"),
        format!("ALTER TABLE p DROP COLUMN up, {ID_TO_TEXT}"),
        format!("ALTER TABLE p {UP_TO_TEXT}"),
    ];

    // Act
    let results = statements.map(|statement| {
        let fixture = sql_fixture(
            "statement-key-dropped",
            &[
                "CREATE TABLE p (id INT PRIMARY KEY, up BIGINT REFERENCES p (id))",
                "INSERT INTO p VALUES (1, NULL), (2, 1)",
            ],
        );
        outcome(&fixture, &statement)
    });

    // Assert
    assert_eq!(results, ["ok", "ok", "ok", "42804"]);
}

#[test]
fn should_check_a_key_against_the_types_of_earlier_statements_of_a_transaction() {
    // Arrange
    let fixture = sql_fixture("transaction-key-types", &TABLE);

    // Act
    let results = outcomes(
        &fixture,
        &[
            "BEGIN",
            &format!("ALTER TABLE p {ID_TO_TEXT}"),
            &format!("ALTER TABLE p {UP_TO_TEXT}"),
            &format!("ALTER TABLE p {KEY}"),
            "COMMIT",
            "INSERT INTO p VALUES ('3', '9')",
        ],
    );

    // Assert
    assert_eq!(results, ["ok", "ok", "ok", "ok", "ok", "23503"]);
}

#[test]
fn should_accept_a_self_reference_of_a_new_table_wherever_its_key_is_declared() {
    // Arrange
    let fixture = sql_fixture("new-table-self-reference", &[]);

    // Act
    let results = outcomes(
        &fixture,
        &[
            "CREATE TABLE s (boss TEXT REFERENCES s (id), id TEXT PRIMARY KEY)",
            "CREATE TABLE t (id SERIAL, boss INT, PRIMARY KEY (id), \
             FOREIGN KEY (boss) REFERENCES t)",
        ],
    );

    // Assert
    assert_eq!(results, ["ok", "ok"]);
}
