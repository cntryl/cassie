//! Open issues about unique: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2417.
#[test]
fn should_enforce_a_unique_column_beside_a_composite_unique() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE t ("Id" INT UNIQUE, e INT, UNIQUE ("Id", e))"#,
        "INSERT INTO t VALUES (1, 1)",
        r#"CREATE TABLE u ("Id" INT, e INT, UNIQUE ("Id", e), UNIQUE ("Id"))"#,
    ]);
    let script = [
        sql("INSERT INTO t VALUES (1, 2)").fails("23505"),
        sql("INSERT INTO u VALUES (1, 1), (1, 2)").fails("23505"),
        sql("CREATE TABLE p (d INT UNIQUE, e INT, UNIQUE (d, e))").completes("CREATE TABLE"),
        sql("INSERT INTO p VALUES (1, 1), (1, 2)").fails("23505"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2418.
#[test]
fn should_name_the_violated_constraint_beside_a_composite_key() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE one (a INT, b INT, PRIMARY KEY (a, b), CONSTRAINT one_b UNIQUE (b))",
        "INSERT INTO one VALUES (1, 1)",
    ]);
    let script = [
        sql("INSERT INTO one VALUES (2, 1)")
            .fails("23505")
            .with_error_field('n', "one_b"),
        sql("INSERT INTO one VALUES (1, 1)")
            .fails("23505")
            .with_error_field('n', "one_b"),
        sql("CREATE TABLE doubled (id INT PRIMARY KEY UNIQUE)").completes("CREATE TABLE"),
        sql("INSERT INTO doubled VALUES (1)").completes("INSERT 0 1"),
        sql("INSERT INTO doubled VALUES (1)")
            .fails("23505")
            .with_error_field('n', "doubled_pkey"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2528.
#[test]
fn should_refuse_a_duplicate_key_in_the_update_that_creates_it() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE d (id INT PRIMARY KEY, a INT)",
        "CREATE UNIQUE INDEX du ON d (a)",
        "INSERT INTO d VALUES (1, 1), (2, 2)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("SAVEPOINT s").completes("SAVEPOINT"),
        sql("UPDATE d SET a = 9").fails("23505"),
        sql("ROLLBACK TO s").completes("ROLLBACK"),
        sql("UPDATE d SET a = 3 WHERE id = 1").completes("UPDATE 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("UPDATE d SET a = 9").fails("23505"),
        sql("SELECT id, a FROM d ORDER BY id").returns(&["1|3", "2|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2528.
#[test]
fn should_refuse_a_duplicate_composite_key_in_the_update_that_creates_it() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE e (id INT PRIMARY KEY, a INT, b INT, UNIQUE (a, b))",
        "INSERT INTO e VALUES (1, 1, 1), (2, 2, 2)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE e SET a = 9, b = 9").fails("23505"),
        sql("ROLLBACK").completes("ROLLBACK"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_name_a_composite_key_without_the_quotes_of_its_columns() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(r#"CREATE TABLE u ("Id" INT, e INT, UNIQUE ("Id", e), UNIQUE ("Id"))"#)
            .completes("CREATE TABLE"),
        sql("SELECT conname FROM pg_constraint WHERE conrelid = 'u'::regclass ORDER BY 1")
            .returns(&["u_Id_e_key", "u_Id_key"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
