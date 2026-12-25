//! Element-wise conversion when an array value is cast to another array type.

use cassie::types::Value;

use crate::support_sql_fixture::sql_fixture;

#[test]
fn should_cast_numeric_array_constructors_to_other_numeric_array_types() {
    // Arrange
    let fixture = sql_fixture("array-element-casts", &[]);
    let cases = [
        ("SELECT (ARRAY[1.0, 2.0, 3.0]::real[])::TEXT", "{1,2,3}"),
        ("SELECT (ARRAY[1.5, 2.5]::float8[])::TEXT", "{1.5,2.5}"),
        ("SELECT (ARRAY[1.0, 2.0]::int[])::TEXT", "{1,2}"),
        ("SELECT (ARRAY[1.5, 2.5]::int[])::TEXT", "{2,3}"),
        ("SELECT (ARRAY[1.0, 2.0]::bigint[])::TEXT", "{1,2}"),
        ("SELECT (ARRAY[1, 2]::real[])::TEXT", "{1,2}"),
        ("SELECT (ARRAY[1, 2]::numeric[])::TEXT", "{1,2}"),
    ];

    // Act
    let failures = cases
        .iter()
        .filter_map(|(sql, expected)| match fixture.execute(sql) {
            Ok(result) if result.rows() == [vec![Value::String((*expected).to_owned())]] => None,
            Ok(result) => Some(format!(
                "{sql}: expected {expected}, got {:?}",
                result.rows()
            )),
            Err(error) => Some(format!("{sql}: {error}")),
        })
        .collect::<Vec<_>>();

    // Assert
    assert!(failures.is_empty(), "{}", failures.join("; "));
}

#[test]
fn should_assign_decimal_constructors_and_trim_character_array_elements() {
    // Arrange
    let fixture = sql_fixture(
        "issue-2253-2197-array-assignment",
        &[
            "CREATE TABLE fa (f FLOAT[])",
            "CREATE TABLE va (a VARCHAR(3)[])",
        ],
    );

    // Act
    fixture
        .execute("INSERT INTO fa VALUES (ARRAY[1.5])")
        .expect("insert float array");
    fixture
        .execute("UPDATE fa SET f = ARRAY[2.5]")
        .expect("update float array");
    fixture
        .execute("INSERT INTO va VALUES (ARRAY['abc  '])")
        .expect("insert trailing-space varchar array");
    let stored = fixture.rows("SELECT f::text, a::text FROM fa CROSS JOIN va");
    let too_long = fixture.error("INSERT INTO va VALUES (ARRAY['abcd'])");

    // Assert
    assert_eq!(
        stored,
        vec![vec![Value::String("{2.5}".to_owned()), Value::String("{abc}".to_owned())]]
    );
    assert_eq!(too_long.sql_state(), "22001");
}
