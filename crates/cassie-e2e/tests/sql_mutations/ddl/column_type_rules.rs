//! The rules of a table across `ALTER COLUMN ... TYPE` (#2179): constraints
//! apply to the converted values, rows staged by the transaction are converted
//! with the stored ones, and foreign keys keep types that compare. Expected
//! values and codes are PostgreSQL 18.6's.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

fn state(fixture: &SqlFixture, sql: &str) -> &'static str {
    match fixture.execute(sql) {
        Ok(_) => "accepted",
        Err(error) => error.sql_state(),
    }
}

fn run(fixture: &SqlFixture, statements: &[&str]) {
    for sql in statements {
        fixture
            .execute(sql)
            .unwrap_or_else(|error| panic!("statement failed: {sql}: {error}"));
    }
}

/// A table with one column `c` and one row in it.
fn table(declared: &str, literal: &str) -> SqlFixture {
    sql_fixture(
        "type-rules",
        &[
            &format!("CREATE TABLE ruled (id INT PRIMARY KEY, c {declared})"),
            &format!("INSERT INTO ruled VALUES (1, {literal})"),
        ],
    )
}

fn observed(fixture: &SqlFixture) -> Vec<Vec<Value>> {
    fixture.rows("SELECT c::text, pg_typeof(c)::text FROM ruled ORDER BY id")
}

#[test]
fn should_check_the_constraints_of_the_column_on_converted_values() {
    // Arrange
    let cases = [
        ("NUMERIC CHECK (c > 0)", "0.4", "INT USING c::INT", "23514"),
        ("NUMERIC CHECK (c > 0)", "0.4", "INT", "23514"),
        ("INT CHECK (c > 0)", "1", "BIGINT USING -c", "23514"),
        (
            "VARCHAR(10) CHECK (c <> 'abc')",
            "'abcd'",
            "CHAR(3) USING substr(c, 1, 3)",
            "23514",
        ),
        ("INT NOT NULL", "1", "INT USING NULL", "23502"),
        ("INT CHECK (c > 0)", "1", "TEXT", "42883"),
        ("TEXT CHECK (c <> 'x')", "'1'", "INT USING c::INT", "42883"),
    ];
    for (declared, literal, change, code) in cases {
        let fixture = table(declared, literal);
        let before = observed(&fixture);

        // Act
        let altered = state(
            &fixture,
            &format!("ALTER TABLE ruled ALTER c TYPE {change}"),
        );

        // Assert
        assert_eq!(altered, code, "{declared} to {change}");
        assert_eq!(observed(&fixture), before, "{declared} to {change}");
    }
}

#[test]
fn should_keep_a_check_on_the_new_type_after_a_change() {
    // Arrange
    let fixture = table("NUMERIC CHECK (c > '0')", "5");

    // Act
    let altered = state(&fixture, "ALTER TABLE ruled ALTER c TYPE INT");

    // Assert
    assert_eq!(altered, "accepted");
    assert_eq!(
        state(&fixture, "INSERT INTO ruled VALUES (2, 7)"),
        "accepted"
    );
    assert_eq!(state(&fixture, "INSERT INTO ruled VALUES (3, -1)"), "23514");
}

#[test]
fn should_convert_the_rows_that_the_transaction_has_staged() {
    // Arrange
    for using in ["", " USING a::TIMESTAMPTZ"] {
        let fixture = sql_fixture(
            "type-rules-staged",
            &[
                "SET TIME ZONE 'Europe/Berlin'",
                "CREATE TABLE s (id INT PRIMARY KEY, a TIMESTAMP, c NUMERIC CHECK (c > 0))",
                "INSERT INTO s VALUES (1, '2026-01-01 12:00:00', 0.4)",
                "BEGIN",
                "INSERT INTO s VALUES (2, '2026-01-01 12:00:00', 1.6)",
                "UPDATE s SET c = 5 WHERE id = 1",
            ],
        );

        // Act
        let moved = state(
            &fixture,
            &format!("ALTER TABLE s ALTER a TYPE TIMESTAMPTZ{using}"),
        );
        let narrowed = state(&fixture, "ALTER TABLE s ALTER c TYPE INT");

        // Assert
        assert_eq!((moved, narrowed), ("accepted", "accepted"), "{using}");
        run(&fixture, &["COMMIT"]);
        let at_noon = text("2026-01-01 12:00:00+01");
        assert_eq!(
            fixture.rows("SELECT a::text, c::text FROM s ORDER BY id"),
            vec![vec![at_noon.clone(), text("5")], vec![at_noon, text("2")]],
            "{using}"
        );
    }
}

#[test]
fn should_check_the_rows_that_the_transaction_has_staged() {
    // Arrange
    let fixture = table("NUMERIC CHECK (c > 0)", "5");
    run(&fixture, &["BEGIN", "INSERT INTO ruled VALUES (2, 0.4)"]);

    // Act
    let altered = state(&fixture, "ALTER TABLE ruled ALTER c TYPE INT");

    // Assert
    assert_eq!(altered, "23514");
    run(&fixture, &["ROLLBACK"]);
    assert_eq!(observed(&fixture), vec![vec![text("5"), text("numeric")]]);
}

#[test]
fn should_refuse_a_foreign_key_between_types_that_do_not_compare() {
    // Arrange
    let cases = [
        ("BIGINT", "ALTER TABLE child ALTER p TYPE TEXT"),
        ("BIGINT", "ALTER TABLE parent ALTER id TYPE TEXT"),
        ("UUID", "ALTER TABLE child ALTER p TYPE TEXT"),
        ("NUMERIC", "ALTER TABLE child ALTER p TYPE DOUBLE PRECISION"),
        ("TEXT", "ALTER TABLE parent ALTER id TYPE INT USING id::INT"),
    ];
    for (key, change) in cases {
        let fixture = sql_fixture(
            "type-rules-keys",
            &[
                &format!("CREATE TABLE parent (id {key} PRIMARY KEY)"),
                &format!("CREATE TABLE child (p {key} REFERENCES parent(id))"),
            ],
        );

        // Act
        let altered = state(&fixture, change);

        // Assert
        assert_eq!(altered, "42804", "{key}: {change}");
    }
}

#[test]
fn should_keep_a_foreign_key_between_types_that_compare() {
    // Arrange
    let cases = [
        ("BIGINT", "ALTER TABLE child ALTER p TYPE INT"),
        ("NUMERIC", "ALTER TABLE child ALTER p TYPE INT"),
        ("VARCHAR(10)", "ALTER TABLE child ALTER p TYPE TEXT"),
        ("DATE", "ALTER TABLE parent ALTER id TYPE TIMESTAMP"),
    ];
    for (key, change) in cases {
        let fixture = sql_fixture(
            "type-rules-keys",
            &[
                &format!("CREATE TABLE parent (id {key} PRIMARY KEY)"),
                &format!("CREATE TABLE child (p {key} REFERENCES parent(id))"),
            ],
        );

        // Act
        let altered = state(&fixture, change);

        // Assert
        assert_eq!(altered, "accepted", "{key}: {change}");
    }
}

#[test]
fn should_refuse_a_type_that_a_self_referencing_key_cannot_compare() {
    // Arrange
    let fixture = sql_fixture(
        "type-rules-self",
        &["CREATE TABLE staff (id INT PRIMARY KEY, boss INT REFERENCES staff(id))"],
    );

    // Act
    let one_side = state(&fixture, "ALTER TABLE staff ALTER boss TYPE TEXT");
    let both_sides = state(
        &fixture,
        "ALTER TABLE staff ALTER id TYPE TEXT, ALTER boss TYPE TEXT",
    );

    // Assert
    assert_eq!((one_side, both_sides), ("42804", "accepted"));
}

#[test]
fn should_check_both_retyped_ends_of_a_self_reference_together() {
    for changes in [
        "ALTER id TYPE BIGINT USING id + 10, ALTER boss TYPE BIGINT USING boss + 10",
        "ALTER boss TYPE BIGINT USING boss + 10, ALTER id TYPE BIGINT USING id + 10",
    ] {
        // Arrange
        let fixture = sql_fixture(
            "type-rules-self-pair",
            &[
                "CREATE TABLE staff (id INT PRIMARY KEY, boss INT REFERENCES staff(id))",
                "INSERT INTO staff VALUES (1, 1)",
            ],
        );

        // Act
        let altered = state(&fixture, &format!("ALTER TABLE staff {changes}"));

        // Assert
        assert_eq!(altered, "accepted", "{changes}");
        assert_eq!(
            fixture.rows("SELECT id, boss FROM staff"),
            [[Value::Int64(11), Value::Int64(11)]]
        );
        assert_eq!(state(&fixture, "INSERT INTO staff VALUES (12, 1)"), "23503");
    }
}

#[test]
fn should_reject_a_retyped_self_reference_when_the_final_key_is_missing() {
    // Arrange
    let fixture = sql_fixture(
        "type-rules-self-missing",
        &[
            "CREATE TABLE staff (id INT PRIMARY KEY, boss INT REFERENCES staff(id))",
            "INSERT INTO staff VALUES (1, 1)",
        ],
    );

    // Act
    let altered = state(
        &fixture,
        "ALTER TABLE staff ALTER id TYPE BIGINT USING id + 10, ALTER boss TYPE BIGINT USING boss + 11",
    );

    // Assert
    assert_eq!(altered, "23503");
    assert_eq!(
        fixture.rows("SELECT id, boss, pg_typeof(id)::text, pg_typeof(boss)::text FROM staff"),
        [[
            Value::Int64(1),
            Value::Int64(1),
            text("integer"),
            text("integer")
        ]]
    );
}

#[test]
fn should_report_the_child_when_retyping_either_end_breaks_a_foreign_key() {
    // Arrange
    let fixture = sql_fixture("type-rules-inbound", &[]);
    fixture
        .cassie
        .startup()
        .expect("initialize database namespaces");
    run(
        &fixture,
        &[
            "CREATE TABLE parent (id INT PRIMARY KEY)",
            "CREATE TABLE child (pid INT CONSTRAINT child_link REFERENCES parent(id))",
            "INSERT INTO parent VALUES (12)",
            "INSERT INTO child VALUES (12)",
        ],
    );

    // Act
    let errors = [
        fixture.error("ALTER TABLE child ALTER pid TYPE BIGINT USING pid + 10"),
        fixture.error("ALTER TABLE parent ALTER id TYPE BIGINT USING id + 30"),
    ];

    // Assert
    for error in errors {
        let cassie_runtime::CassieError::ForeignKeyViolation {
            table,
            column,
            constraint,
            referenced_table,
            referenced_column,
            ..
        } = error
        else {
            panic!("expected the child reference to fail: {error:?}");
        };
        assert_eq!(table, "postgres.public.child");
        assert_eq!(column, "pid");
        assert_eq!(constraint, "child_link");
        assert_eq!(&*referenced_table, "postgres.public.parent");
        assert_eq!(&*referenced_column, "id");
    }
    assert_eq!(
        fixture.rows("SELECT id, pg_typeof(id)::text FROM parent"),
        [[Value::Int64(12), text("integer")]]
    );
    assert_eq!(
        fixture.rows("SELECT pid, pg_typeof(pid)::text FROM child"),
        [[Value::Int64(12), text("integer")]]
    );
}

#[test]
fn should_check_only_the_transaction_visible_child_rows_during_a_retype() {
    // Arrange
    let fixture = sql_fixture(
        "type-rules-staged-child",
        &[
            "CREATE TABLE parent (id INT PRIMARY KEY)",
            "CREATE TABLE child (id INT PRIMARY KEY, pid INT REFERENCES parent(id))",
            "INSERT INTO parent VALUES (1), (2), (12)",
            "INSERT INTO child VALUES (1, 1), (2, 1)",
        ],
    );
    run(
        &fixture,
        &[
            "BEGIN",
            "DELETE FROM child WHERE id = 1",
            "UPDATE child SET pid = 2 WHERE id = 2",
        ],
    );

    // Act
    run(
        &fixture,
        &[
            "ALTER TABLE child ALTER pid TYPE BIGINT USING pid + 10",
            "COMMIT",
        ],
    );

    // Assert
    assert_eq!(
        fixture.rows("SELECT id, pid FROM child"),
        [[Value::Int64(2), Value::Int64(12)]]
    );
}

#[test]
fn should_check_parent_retypes_against_visible_child_rows() {
    // Arrange
    let fixture = sql_fixture(
        "type-rules-parent-staged",
        &[
            "CREATE TABLE parent (id INT PRIMARY KEY)",
            "CREATE TABLE child (id INT PRIMARY KEY, pid INT REFERENCES parent(id))",
            "INSERT INTO parent VALUES (12)",
            "INSERT INTO child VALUES (1, 12), (2, 12)",
        ],
    );
    let retype = "ALTER TABLE parent ALTER id TYPE BIGINT USING id + 30";
    run(
        &fixture,
        &[
            "BEGIN",
            "DELETE FROM child WHERE id = 1",
            "UPDATE child SET pid = NULL WHERE id = 2",
            "SAVEPOINT before_child",
            "INSERT INTO child VALUES (3, 12)",
        ],
    );

    // Act
    let rejected = state(&fixture, retype);
    run(&fixture, &["ROLLBACK TO before_child", retype, "COMMIT"]);

    // Assert
    assert_eq!(rejected, "23503");
    assert_eq!(fixture.rows("SELECT id FROM parent"), [[Value::Int64(42)]]);
    assert_eq!(
        fixture.rows("SELECT id, pid FROM child"),
        [[Value::Int64(2), Value::Null]]
    );
}
