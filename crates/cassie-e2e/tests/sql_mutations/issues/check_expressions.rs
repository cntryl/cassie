//! `CHECK` with any expression over the columns of the row (#2516). Expected results
//! are those of `PostgreSQL`.

use crate::support_sql_script::{sql, Database};

/// Refs #2516.
#[test]
fn should_accept_as_well_as_enforce_the_check_of_table_c1() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE c1 (e TEXT CHECK (e IN ('a','b')))").completes("CREATE TABLE"),
        sql("INSERT INTO c1 VALUES ('z')").fails("23514"),
        sql("INSERT INTO c1 VALUES ('a')").completes("INSERT 0 1"),
        sql("UPDATE c1 SET e = 'z'").fails("23514"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2516.
#[test]
fn should_accept_as_well_as_enforce_the_check_of_table_c2() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE c2 (e TEXT, CHECK (e = 'a' OR e = 'b'))").completes("CREATE TABLE"),
        sql("INSERT INTO c2 VALUES ('z')").fails("23514"),
        sql("INSERT INTO c2 VALUES ('b')").completes("INSERT 0 1"),
        sql("UPDATE c2 SET e = 'z'").fails("23514"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2516.
#[test]
fn should_accept_as_well_as_enforce_the_check_of_table_c4() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE c4 (e INT CHECK (e BETWEEN 1 AND 5))").completes("CREATE TABLE"),
        sql("INSERT INTO c4 VALUES (6)").fails("23514"),
        sql("INSERT INTO c4 VALUES (5)").completes("INSERT 0 1"),
        sql("UPDATE c4 SET e = 6").fails("23514"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2516.
#[test]
fn should_accept_as_well_as_enforce_the_check_of_table_c5() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE c5 (e INT CHECK (e > 0 AND e < 10))").completes("CREATE TABLE"),
        sql("INSERT INTO c5 VALUES (10)").fails("23514"),
        sql("INSERT INTO c5 VALUES (9)").completes("INSERT 0 1"),
        sql("UPDATE c5 SET e = 10").fails("23514"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2516.
#[test]
fn should_accept_as_well_as_enforce_the_check_of_table_c7() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE c7 (e TEXT CHECK (length(e) > 2))").completes("CREATE TABLE"),
        sql("INSERT INTO c7 VALUES ('ab')").fails("23514"),
        sql("INSERT INTO c7 VALUES ('abc')").completes("INSERT 0 1"),
        sql("UPDATE c7 SET e = 'ab'").fails("23514"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2516.
#[test]
fn should_accept_as_well_as_enforce_the_check_of_table_c8() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE c8 (e TEXT CHECK (e = ANY (ARRAY['a','b'])))").completes("CREATE TABLE"),
        sql("INSERT INTO c8 VALUES ('z')").fails("23514"),
        sql("INSERT INTO c8 VALUES ('a')").completes("INSERT 0 1"),
        sql("UPDATE c8 SET e = 'z'").fails("23514"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2516.
#[test]
fn should_accept_as_well_as_enforce_the_check_of_table_c10() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE c10 (e TEXT CHECK (e ~ '^[a-z]+$'))").completes("CREATE TABLE"),
        sql("INSERT INTO c10 VALUES ('A1')").fails("23514"),
        sql("INSERT INTO c10 VALUES ('ab')").completes("INSERT 0 1"),
        sql("UPDATE c10 SET e = 'A1'").fails("23514"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2516.
#[test]
fn should_accept_as_well_as_enforce_the_check_of_table_c12() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE c12 (e TEXT CHECK (e IS NOT NULL))").completes("CREATE TABLE"),
        sql("INSERT INTO c12 VALUES (NULL)").fails("23514"),
        sql("INSERT INTO c12 VALUES ('')").completes("INSERT 0 1"),
        sql("UPDATE c12 SET e = NULL").fails("23514"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2516.
#[test]
fn should_accept_as_well_as_enforce_the_check_of_table_h() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE h (e TEXT CHECK ((e in ('a','b'))))").completes("CREATE TABLE"),
        sql("INSERT INTO h VALUES ('z')").fails("23514"),
        sql("INSERT INTO h VALUES ('a')").completes("INSERT 0 1"),
        sql("UPDATE h SET e = 'z'").fails("23514"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2516.
#[test]
fn should_enforce_a_check_over_two_columns_on_every_way_to_write() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE d (a INT, b INT, CHECK (a < b))").completes("CREATE TABLE"),
        sql("INSERT INTO d VALUES (1, 2), (NULL, 1)").completes("INSERT 0 2"),
        sql("INSERT INTO d VALUES (2, 1)").fails("23514"),
        sql("UPDATE d SET a = 5 WHERE a = 1").fails("23514"),
        sql("MERGE INTO d USING (SELECT 3 AS a, 1 AS b) s ON d.a = s.a WHEN NOT MATCHED THEN INSERT VALUES (s.a, s.b)").fails("23514"),
        sql("COPY d FROM STDIN").copy_input("3\t1\n").fails("23514"),
        sql("ALTER TABLE d RENAME COLUMN a TO z").completes("ALTER TABLE"),
        sql("INSERT INTO d VALUES (2, 1)").fails("23514"),
        sql("SELECT z, b FROM d ORDER BY b").returns(&["NULL|1", "1|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2516.
#[test]
fn should_check_the_stored_rows_when_an_expression_check_is_added() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE al (a INT, b INT)",
        "INSERT INTO al VALUES (2, 1)",
    ]);
    let script = [
        sql("ALTER TABLE al ADD CONSTRAINT al_ck CHECK (a < b)").fails("23514"),
        sql("DELETE FROM al").completes("DELETE 1"),
        sql("ALTER TABLE al ADD CONSTRAINT al_ck CHECK (a < b)").completes("ALTER TABLE"),
        sql("INSERT INTO al VALUES (2, 1)").fails("23514"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2516.
#[test]
fn should_refuse_subqueries_aggregates_as_well_as_window_functions_in_a_check() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TABLE b1 (a INT CHECK (a > (SELECT 1)))").fails("0A000"),
        sql("CREATE TABLE b2 (a INT CHECK (sum(a) > 1))").fails("42803"),
        sql("CREATE TABLE b3 (a INT CHECK (row_number() OVER () > 1))").fails("42P20"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
