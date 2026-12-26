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

/// Refs #2576.
#[test]
fn should_keep_a_stored_generated_column_current_on_every_write() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE g (id INT PRIMARY KEY, e INT GENERATED ALWAYS AS (id * 2) STORED)").completes("CREATE TABLE"),
        sql("INSERT INTO g (id) VALUES (1), (2) RETURNING id, e").returns(&["1|2", "2|4"]),
        sql("UPDATE g SET id = 5 WHERE id = 1 RETURNING id, e").returns(&["5|10"]),
        sql("INSERT INTO g (id) VALUES (2) ON CONFLICT (id) DO UPDATE SET id = 7 RETURNING id, e").returns(&["7|14"]),
        sql("MERGE INTO g USING (SELECT 7 AS i) s ON g.id = s.i WHEN MATCHED THEN UPDATE SET id = 8").completes("MERGE 1"),
        sql("COPY g (id) FROM STDIN").copy_input("9\n").completes("COPY 1"),
        sql("SELECT id, e FROM g ORDER BY id").returns(&["5|10", "8|16", "9|18"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2576.
#[test]
fn should_refuse_a_write_to_a_generated_column() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE g (id INT PRIMARY KEY, e INT GENERATED ALWAYS AS (id * 2) STORED)")
            .completes("CREATE TABLE"),
        sql("INSERT INTO g VALUES (20, 1)").fails("428C9"),
        sql("INSERT INTO g (id, e) VALUES (20, DEFAULT) RETURNING e").returns(&["40"]),
        sql("UPDATE g SET e = 1").fails("428C9"),
        sql("ALTER TABLE g ADD COLUMN f INT GENERATED ALWAYS AS (id + 1) STORED")
            .completes("ALTER TABLE"),
        sql("SELECT id, e, f FROM g").returns(&["20|40|21"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
