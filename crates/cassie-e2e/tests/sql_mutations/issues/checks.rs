//! Open issues about checks: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2312.
#[test]
fn should_keep_the_first_check_when_a_column_gets_a_second_one() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s (v INT CHECK (v > 0))",
        "ALTER TABLE s ADD CONSTRAINT s_small CHECK (v < 10)",
    ]);
    let script = [
        sql("INSERT INTO s VALUES (-5)").fails("23514"),
        sql("INSERT INTO s VALUES (15)").fails("23514"),
        sql(
            "SELECT conname FROM pg_constraint WHERE conrelid = 's'::regclass AND contype = \
             'c' ORDER BY conname",
        )
        .returns(&["s_small", "s_v_check"]),
        sql("CREATE TABLE r (v INT CHECK (v > 0) CHECK (v < 10))").completes("CREATE TABLE"),
        sql("INSERT INTO r VALUES (-5)").fails("23514"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2370.
#[test]
fn should_check_the_rows_of_the_transaction_that_adds_a_check() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT)"]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO t VALUES (3)").completes("INSERT 0 1"),
        sql("ALTER TABLE t ADD CHECK (id < 3)").fails("23514"),
        sql("COMMIT").completes("ROLLBACK"),
        sql("SELECT * FROM t").returns_nothing(),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2370.
#[test]
fn should_check_the_rows_of_the_transaction_that_sets_not_null() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE r (v INT)"]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO r VALUES (NULL)").completes("INSERT 0 1"),
        sql("ALTER TABLE r ALTER COLUMN v SET NOT NULL").fails("23502"),
        sql("COMMIT").completes("ROLLBACK"),
        sql("SELECT count(*) FROM r").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2370.
#[test]
fn should_not_check_a_row_that_the_transaction_deleted() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE i (v INT)", "INSERT INTO i VALUES (50)"]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("DELETE FROM i").completes("DELETE 1"),
        sql("ALTER TABLE i ADD CONSTRAINT ic CHECK (v < 10)").completes("ALTER TABLE"),
        sql("COMMIT").completes("COMMIT"),
        sql("INSERT INTO i VALUES (50)").fails("23514"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2370.
#[test]
fn should_check_the_rows_of_the_transaction_that_adds_a_foreign_key() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE c (pid INT)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO c VALUES (3)").completes("INSERT 0 1"),
        sql("ALTER TABLE c ADD CONSTRAINT fk FOREIGN KEY (pid) REFERENCES p (id)").fails("23503"),
        sql("COMMIT").completes("ROLLBACK"),
        sql("SELECT count(*) FROM c").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2371.
#[test]
fn should_keep_casts_in_check_rules() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE c1 (n INT, CHECK (n > 2.5::int))"]);
    let script = [
        sql("INSERT INTO c1 VALUES (3)").fails("23514"),
        sql("CREATE TABLE c2 (s TEXT, CHECK (s::int > 5))").completes("CREATE TABLE"),
        sql("INSERT INTO c2 VALUES ('4')").fails("23514"),
        sql("INSERT INTO c2 VALUES ('10')").completes("INSERT 0 1"),
        sql("INSERT INTO c2 VALUES ('bad')").fails("22P02"),
        sql("CREATE TABLE c3 (t TIMESTAMP, CHECK (t::date = '2026-01-01'::date))")
            .completes("CREATE TABLE"),
        sql("INSERT INTO c3 VALUES ('2026-01-01 10:00')").completes("INSERT 0 1"),
        sql("INSERT INTO c3 VALUES ('2026-01-02 10:00')").fails("23514"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2371.
#[test]
fn should_accept_casts_or_decimal_arrays_in_defaults() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE c4 (id INT, g TEXT DEFAULT 1::text || 'x')").completes("CREATE TABLE"),
        sql(
            "CREATE TABLE c5 (id INT, a NUMERIC[] DEFAULT ARRAY[2.5, -2.5], b NUMERIC DEFAULT \
             (1.5 + 1))",
        )
        .completes("CREATE TABLE"),
        sql("INSERT INTO c4 (id) VALUES (1) RETURNING g").returns(&["1x"]),
        sql("CREATE TABLE c6 (id INT DEFAULT 1 + 2 NOT NULL, t TEXT DEFAULT 'a' || 'b' CHECK (t <> 'x'))").completes("CREATE TABLE"),
        sql("INSERT INTO c6 DEFAULT VALUES RETURNING id, t").returns(&["3|ab"]),
        sql("INSERT INTO c5 (id) VALUES (1) RETURNING a, b").returns(&["{2.5,-2.5}|2.5"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2456.
#[test]
fn should_apply_the_check_of_a_new_column_to_the_column_it_names() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, c INT)",
        "ALTER TABLE t ADD COLUMN d INT CHECK (c > 0)",
    ]);
    let script = [
        sql("INSERT INTO t VALUES (2, 6, -7)").completes("INSERT 0 1"),
        sql("INSERT INTO t VALUES (3, -6, 7)").fails("23514"),
        sql("ALTER TABLE t ADD COLUMN e INT CHECK (nothing > 0)").fails("42703"),
        // PostgreSQL accepts two columns (#2516); Cassie may still refuse them.
        sql("ALTER TABLE t ADD COLUMN f INT CHECK (f > c)")
            .completes("ALTER TABLE")
            .or_fails("0A000"),
        sql("ALTER TABLE t ADD COLUMN g INT NOT NULL DEFAULT 7 CHECK (c < 10)")
            .completes("ALTER TABLE"),
        sql("INSERT INTO t (id, c, d) VALUES (4, 10, 1)").fails("23514"),
        sql("INSERT INTO t (id, c, d) VALUES (5, 8, -1) RETURNING g").returns(&["7"]),
        sql("INSERT INTO t (id, c, d, g) VALUES (6, 5, -1, NULL)").fails("23502"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2371.
#[test]
fn should_evaluate_each_check_with_its_declared_operand_types() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE cast_checks (s TEXT CHECK (s::int > 5), t TEXT CHECK \
         (t::date = '2026-01-01'::date), p TEXT CHECK (p LIKE 'pre%'))",
    ]);
    let script = [
        sql("INSERT INTO cast_checks VALUES ('6', '2026-01-01', 'prefix')").completes("INSERT 0 1"),
        sql("INSERT INTO cast_checks VALUES ('999999999999999999999', '2026-01-01', 'prefix')")
            .fails("22003"),
        sql("INSERT INTO cast_checks VALUES ('6', 'not-a-date', 'prefix')").fails("22007"),
        sql("INSERT INTO cast_checks VALUES ('6', '2026-01-01', 'other')").fails("23514"),
        sql("SELECT pg_get_constraintdef(oid) FROM pg_constraint \
             WHERE conrelid = 'cast_checks'::regclass AND conname = 'cast_checks_s_check'")
        .returns(&["CHECK (((s)::integer > 5))"]),
        sql("SELECT pg_get_constraintdef(oid) FROM pg_constraint \
             WHERE conrelid = 'cast_checks'::regclass AND conname = 'cast_checks_p_check'")
        .returns(&["CHECK ((p LIKE 'pre%'))"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2371.
#[test]
fn should_backfill_a_column_from_its_constant_default_expression() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE expression_default (id INT PRIMARY KEY)",
        "INSERT INTO expression_default VALUES (1), (2)",
    ]);
    let script = [
        sql("ALTER TABLE expression_default ADD COLUMN n NUMERIC DEFAULT (1.5 + 1)")
            .completes("ALTER TABLE"),
        sql("SELECT n FROM expression_default ORDER BY id").returns(&["2.5", "2.5"]),
        sql("INSERT INTO expression_default (id) VALUES (3) RETURNING n").returns(&["2.5"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2370.
#[test]
fn should_check_an_updated_row_when_the_transaction_adds_a_check() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT)", "INSERT INTO t VALUES (1)"]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE t SET id = 5").completes("UPDATE 1"),
        sql("ALTER TABLE t ADD CHECK (id < 3)").fails("23514"),
        sql("COMMIT").completes("ROLLBACK"),
        sql("SELECT * FROM t").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2370.
#[test]
fn should_check_a_copied_row_when_the_transaction_adds_a_check() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT)", "INSERT INTO t VALUES (1)"]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("COPY t FROM STDIN")
            .copy_input("9\n")
            .completes("COPY 1"),
        sql("ALTER TABLE t ADD CHECK (id < 3)").fails("23514"),
        sql("COMMIT").completes("ROLLBACK"),
        sql("SELECT * FROM t").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2370.
#[test]
fn should_check_the_rows_of_the_transaction_against_the_check_of_a_new_column() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT)", "INSERT INTO t VALUES (1)"]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO t VALUES (9)").completes("INSERT 0 1"),
        sql("ALTER TABLE t ADD COLUMN e INT CHECK (id < 3)").fails("23514"),
        sql("COMMIT").completes("ROLLBACK"),
        sql("SELECT * FROM t").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2370.
#[test]
fn should_check_an_updated_row_when_the_transaction_sets_not_null() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT)", "INSERT INTO t VALUES (1)"]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE t SET id = NULL").completes("UPDATE 1"),
        sql("ALTER TABLE t ALTER COLUMN id SET NOT NULL").fails("23502"),
        sql("COMMIT").completes("ROLLBACK"),
        sql("SELECT * FROM t").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2370.
#[test]
fn should_check_an_updated_row_when_the_transaction_adds_a_foreign_key() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "INSERT INTO p VALUES (1)",
        "CREATE TABLE c (pid INT)",
        "INSERT INTO c VALUES (1)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE c SET pid = 3").completes("UPDATE 1"),
        sql("ALTER TABLE c ADD CONSTRAINT fk FOREIGN KEY (pid) REFERENCES p (id)").fails("23503"),
        sql("COMMIT").completes("ROLLBACK"),
        sql("SELECT pid FROM c").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
