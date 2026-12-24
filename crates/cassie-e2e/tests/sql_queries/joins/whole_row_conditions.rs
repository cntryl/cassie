//! Whole rows compared in join conditions. They compare as row values, in
//! which a NULL field equals a NULL one.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn row_fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE r (a INT PRIMARY KEY, b TEXT)",
            "INSERT INTO r VALUES (1, 'p'), (2, 'q')",
            "CREATE TABLE s (a INT PRIMARY KEY, b TEXT)",
            "INSERT INTO s VALUES (1, 'p'), (3, 'q')",
            "CREATE TABLE m (a INT, b TEXT)",
            "INSERT INTO m VALUES (1, 'p'), (2, NULL), (NULL, NULL), (4, 'q')",
            "CREATE TABLE n (id INT PRIMARY KEY, b TEXT)",
            "INSERT INTO n VALUES (1, 'p'), (2, NULL), (3, NULL)",
        ],
    )
}

/// The count of each query of `cases` that has another one than expected.
fn wrong_counts(fixture: &SqlFixture, cases: &[(&str, i64)]) -> Vec<String> {
    cases
        .iter()
        .filter_map(|(source, expected)| {
            let sql = format!("SELECT count(*) FROM {source}");
            match fixture.execute(&sql) {
                Ok(result) if result.rows() == [vec![Value::Int64(*expected)]] => None,
                Ok(result) => Some(format!("{sql}: {:?}", result.rows())),
                Err(error) => Some(format!("{sql}: {error}")),
            }
        })
        .collect()
}

fn truth(rows: &[(i64, Option<bool>)]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|(key, equal)| vec![Value::Int64(*key), equal.map_or(Value::Null, Value::Bool)])
        .collect()
}

#[test]
fn should_join_on_whole_rows() {
    // Arrange
    let fixture = row_fixture("whole_row_join");

    // Act
    let wrong = wrong_counts(
        &fixture,
        &[
            ("(SELECT * FROM r) x JOIN (SELECT * FROM r) y ON x = y", 2),
            ("r x JOIN r y ON x = y", 2),
            ("r JOIN s ON r = s", 1),
            ("r x JOIN r y ON y.a = x.a AND x = y", 2),
            ("r x JOIN (SELECT * FROM s) y ON x = y", 1),
        ],
    );
    let outer = fixture.rows("SELECT x.a, y.a FROM r x LEFT JOIN s y ON x = y ORDER BY x.a");

    // Assert
    assert_eq!(wrong, Vec::<String>::new());
    assert_eq!(
        outer,
        vec![
            vec![Value::Int64(1), Value::Int64(1)],
            vec![Value::Int64(2), Value::Null],
        ]
    );
}

#[test]
fn should_compare_null_fields_of_whole_rows_as_values() {
    // Arrange
    let fixture = row_fixture("whole_row_nulls");

    // Act
    let wrong = wrong_counts(
        &fixture,
        &[
            ("m x JOIN m y ON x = y", 4),
            ("m x JOIN m y ON x <> y", 12),
            ("m x JOIN m y ON x IS DISTINCT FROM y", 12),
            ("m x JOIN m y ON x IS NOT DISTINCT FROM y", 4),
            ("m x JOIN m y ON NOT (x = y)", 12),
            ("m x JOIN m y ON x < y", 6),
            ("(SELECT * FROM m) x JOIN (SELECT * FROM m) y ON x = y", 4),
            ("m x, m y WHERE x = y", 4),
            ("m x, m y WHERE x <> y", 12),
            ("m x, m y WHERE (x = y) IS NULL", 0),
            ("m x, m y WHERE x > y", 6),
            ("(SELECT * FROM m) x, (SELECT * FROM m) y WHERE x = y", 4),
            ("n x LEFT JOIN n y ON x = y", 3),
        ],
    );

    // Assert
    assert_eq!(wrong, Vec::<String>::new());
}

#[test]
fn should_give_null_for_a_row_that_an_outer_join_does_not_find() {
    // Arrange
    let fixture = row_fixture("whole_row_missing");

    // Act
    let compared = fixture.rows(
        "SELECT x.id, x = y FROM n x LEFT JOIN n y ON y.id = x.id AND y.id < 3 ORDER BY x.id",
    );

    // Assert
    assert_eq!(
        compared,
        truth(&[(1, Some(true)), (2, Some(true)), (3, None)])
    );
}

#[test]
fn should_refuse_rows_that_do_not_compare() {
    // Arrange
    let fixture = row_fixture("whole_row_mismatch");
    fixture
        .execute("CREATE TABLE wide (a INT, b TEXT, c INT)")
        .expect("create a wider table");
    fixture
        .execute("CREATE TABLE numbers (a INT, b INT)")
        .expect("create a table of other types");

    // Act
    let width = fixture.error("SELECT count(*) FROM m x, wide y WHERE x = y");
    let types = fixture.execute("SELECT count(*) FROM m x JOIN numbers y ON x = y");

    // Assert
    assert_eq!(width.sql_state(), "42804", "{width}");
    assert!(types.is_err(), "text and integer columns do not compare");
}
