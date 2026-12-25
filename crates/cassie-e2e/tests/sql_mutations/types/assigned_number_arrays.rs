//! An array of one number type that is assigned to an array column of another
//! one is converted element by element (#2253, `PostgreSQL` 18.6).

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn numbers(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &["CREATE TABLE numbers \
             (id INT PRIMARY KEY, f FLOAT[], i INT[], s SMALLINT[], b BIGINT[])"],
    )
}

fn run(fixture: &SqlFixture, statements: &[&str]) {
    for sql in statements {
        if let Err(error) = fixture.execute(sql) {
            panic!("{sql}: {error}");
        }
    }
}

/// The cells of the rows of `sql`, row after row.
fn texts(fixture: &SqlFixture, sql: &str) -> Vec<String> {
    fixture
        .rows(sql)
        .into_iter()
        .flatten()
        .map(|value| match value {
            Value::String(text) => text,
            Value::Null => "NULL".to_owned(),
            other => format!("{other:?}"),
        })
        .collect()
}

#[test]
fn should_store_decimal_elements_in_a_float_array_column() {
    // Arrange
    let fixture = numbers("number-arrays-float");

    // Act
    run(
        &fixture,
        &["INSERT INTO numbers (id, f) VALUES (1, ARRAY[1.5])"],
    );
    let inserted = texts(&fixture, "SELECT CAST(f AS TEXT) FROM numbers");
    run(
        &fixture,
        &["UPDATE numbers SET f = ARRAY[2.5] WHERE id = 1"],
    );
    let updated = texts(&fixture, "SELECT CAST(f AS TEXT) FROM numbers");

    // Assert
    assert_eq!(inserted, ["{1.5}"]);
    assert_eq!(updated, ["{2.5}"]);
}

#[test]
fn should_round_fractions_into_whole_number_array_columns() {
    // Arrange
    let fixture = numbers("number-arrays-round");

    // Act
    run(
        &fixture,
        &["INSERT INTO numbers (id, f, i, s, b) VALUES \
           (2, ARRAY[2.5::real], ARRAY[2.5, -2.5, NULL], ARRAY[2.4], ARRAY[2.6])"],
    );
    let stored = texts(
        &fixture,
        "SELECT CAST(f AS TEXT), CAST(i AS TEXT), CAST(s AS TEXT), CAST(b AS TEXT) \
         FROM numbers",
    );

    // Assert
    assert_eq!(stored, ["{2.5}", "{3,-3,NULL}", "{2}", "{3}"]);
}

#[test]
fn should_convert_the_number_elements_of_every_kind_of_write() {
    // Arrange
    let fixture = numbers("number-arrays-writes");
    run(
        &fixture,
        &["INSERT INTO numbers (id, f, i) VALUES (1, '{2.5}', '{2}')"],
    );

    // Act
    run(
        &fixture,
        &[
            "INSERT INTO numbers (id, f) SELECT 4, ARRAY[4.5]",
            "INSERT INTO numbers (id, i) \
             SELECT 5, array_agg(x) FROM (VALUES (1.5), (2.5)) v(x)",
            "INSERT INTO numbers (id) VALUES (4) \
             ON CONFLICT (id) DO UPDATE SET i = ARRAY[4.5]",
            "MERGE INTO numbers USING (SELECT 6 AS k) s ON numbers.id = s.k \
             WHEN NOT MATCHED THEN INSERT (id, f, i) VALUES (s.k, ARRAY[6.5], ARRAY[6.5])",
            "MERGE INTO numbers USING (SELECT 5 AS k) s ON numbers.id = s.k \
             WHEN MATCHED THEN UPDATE SET f = ARRAY[5.5]",
            "UPDATE numbers SET f[2] = 3.5, i[2] = 3.5 WHERE id = 1",
            "UPDATE numbers SET f[3:4] = ARRAY[4.5, 5.5], i[3:4] = ARRAY[4.5, 5.5] \
             WHERE id = 1",
        ],
    );
    let stored = texts(
        &fixture,
        "SELECT CAST(f AS TEXT), CAST(i AS TEXT) FROM numbers ORDER BY id",
    );

    // Assert
    assert_eq!(
        stored,
        [
            "{2.5,3.5,4.5,5.5}",
            "{2,4,5,6}",
            "{4.5}",
            "{5}",
            "{5.5}",
            "{2,3}",
            "{6.5}",
            "{7}",
        ]
    );
}

#[test]
fn should_refuse_an_element_that_is_out_of_range() {
    // Arrange
    let fixture = numbers("number-arrays-range");

    // Act
    let error = fixture.error("INSERT INTO numbers (id, s) VALUES (1, ARRAY[70000.5])");

    // Assert
    assert_eq!(error.sql_state(), "22003");
}
