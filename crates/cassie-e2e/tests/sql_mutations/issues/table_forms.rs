//! Forms of `CREATE TABLE` and `CREATE INDEX` that are open issues. Expected results
//! are those of `PostgreSQL`.

use crate::support_sql_script::{sql, Database};

/// Refs #2363.
#[test]
fn should_create_an_unlogged_table_as_an_ordinary_table() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE UNLOGGED TABLE ul (id INT)").completes("CREATE TABLE"),
        sql("INSERT INTO ul VALUES (1)").completes("INSERT 0 1"),
        sql("SELECT id FROM ul").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2548.
#[test]
fn should_accept_the_storage_options_that_only_tune_postgresql() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE pt (tid INT NOT NULL, bid INT, filler CHAR(84)) WITH (fillfactor=100)").completes("CREATE TABLE"),
        sql("CREATE TABLE av (id INT PRIMARY KEY) WITH (autovacuum_enabled=false, autovacuum_vacuum_scale_factor=0.1)").completes("CREATE TABLE"),
        sql("CREATE INDEX pt_bid ON pt (bid) WITH (fillfactor=90)").completes("CREATE INDEX"),
        sql("ALTER TABLE pt SET (fillfactor=80)").completes("ALTER TABLE"),
        sql("ALTER TABLE pt SET (autovacuum_enabled=false)").completes("ALTER TABLE"),
        sql("CREATE TABLE un (id INT) WITH (no_such_option=1)").fails("22023").or_fails("0A000"),
        sql("CREATE INDEX un_i ON pt (bid) WITH (no_such_option=1)").fails("22023").or_fails("0A000"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
