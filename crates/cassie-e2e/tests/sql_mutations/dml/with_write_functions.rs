//! A data-changing `WITH` query of a `SELECT` calls user functions as any other
//! write does.

use cassie::types::Value;

use super::support_sql_fixture::sql_fixture;

/// A statement, the values it returns and the `(id, c)` rows of `p` after it.
type Case = (&'static str, &'static [i64], &'static [(i64, i64)]);

/// What a statement returned and what it left in `p`, or why it failed.
type Outcome = Result<(Vec<i64>, Vec<(i64, i64)>), String>;

/// The outcome of each statement.
type Outcomes = Vec<(&'static str, Outcome)>;

fn integer(value: &Value) -> i64 {
    match value {
        Value::Int64(value) => *value,
        other => panic!("unexpected value: {other:?}"),
    }
}

fn outcome(number: usize, statement: &str) -> Outcome {
    let fixture = sql_fixture(
        &format!("with_write_functions_{number}"),
        &[
            "CREATE TABLE p (id INT PRIMARY KEY, c INT)",
            "CREATE FUNCTION plus1(a INT) RETURNS INT IMMUTABLE AS 'a + 1'",
            "INSERT INTO p VALUES (1, 1)",
        ],
    );
    let returned = fixture
        .execute(statement)
        .map_err(|error| error.to_string())?
        .rows()
        .iter()
        .map(|row| integer(&row[0]))
        .collect();
    let stored = fixture
        .rows("SELECT id, c FROM p ORDER BY id")
        .iter()
        .map(|row| (integer(&row[0]), integer(&row[1])))
        .collect();
    Ok((returned, stored))
}

fn check(cases: &[Case]) -> (Outcomes, Outcomes) {
    let actual = cases
        .iter()
        .enumerate()
        .map(|(number, (statement, ..))| (*statement, outcome(number, statement)))
        .collect();
    let expected = cases
        .iter()
        .map(|(statement, returned, stored)| (*statement, Ok((returned.to_vec(), stored.to_vec()))))
        .collect();
    (actual, expected)
}

#[test]
fn should_call_a_user_function_in_a_data_changing_with_query_of_a_select() {
    // Arrange
    let cases: [Case; 6] = [
        (
            "WITH u AS (INSERT INTO p VALUES (plus1(8), 1) RETURNING id) SELECT * FROM u",
            &[9],
            &[(1, 1), (9, 1)],
        ),
        (
            "WITH u AS (INSERT INTO p VALUES (2, 1) RETURNING plus1(id) AS n) SELECT n FROM u",
            &[3],
            &[(1, 1), (2, 1)],
        ),
        (
            "WITH u AS (UPDATE p SET c = plus1(c) WHERE id = plus1(0) \
             RETURNING plus1(c) AS n) SELECT n FROM u",
            &[3],
            &[(1, 2)],
        ),
        (
            "WITH u AS (DELETE FROM p WHERE id = plus1(0) RETURNING plus1(c) AS n) \
             SELECT * FROM u",
            &[2],
            &[],
        ),
        (
            "WITH u AS (MERGE INTO p USING (VALUES (1)) s(k) ON p.id = plus1(s.k - 1) \
             WHEN MATCHED THEN UPDATE SET c = plus1(p.c) RETURNING plus1(p.c) AS n) \
             SELECT * FROM u",
            &[3],
            &[(1, 2)],
        ),
        (
            "WITH u AS (INSERT INTO p VALUES (1, 1) ON CONFLICT (id) DO UPDATE \
             SET c = plus1(p.c) RETURNING plus1(id) AS n) SELECT * FROM u",
            &[2],
            &[(1, 2)],
        ),
    ];

    // Act
    let (actual, expected) = check(&cases);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_call_a_user_function_over_the_rows_of_a_data_changing_with_query() {
    // Arrange
    let cases: [Case; 1] = [(
        "WITH u AS (INSERT INTO p VALUES (2, 1) RETURNING id) SELECT plus1(id) FROM u",
        &[3],
        &[(1, 1), (2, 1)],
    )];

    // Act
    let (actual, expected) = check(&cases);

    // Assert
    assert_eq!(actual, expected);
}
