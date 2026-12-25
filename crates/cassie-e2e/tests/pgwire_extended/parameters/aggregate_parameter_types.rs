//! An undeclared parameter beside an aggregate takes the type of the aggregate
//! (#2304, `PostgreSQL` 18.6).

use super::support_wire_sessions::with_wire_fixture;

const SETUP: [&str; 2] = [
    "CREATE TABLE aggregated (id INT, big BIGINT, f DOUBLE PRECISION, v VARCHAR(5))",
    "INSERT INTO aggregated VALUES (1, 2, 2.5, 'b')",
];

/// Each case is a statement, the text of its parameter, the type that describes
/// the parameter and the value that the statement returns.
type Case<'a> = (&'a str, &'a str, i32, &'a str);

/// The parameter types that describe a statement, and its rows.
type Answer = (Vec<i32>, Vec<Vec<Option<String>>>);

fn answers(cases: &[Case<'static>]) -> Vec<Answer> {
    let cases = cases.to_vec();
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for sql in SETUP {
            session.rows(sql).await;
        }
        let mut answers = Vec::with_capacity(cases.len());
        for (sql, parameter, _, _) in cases {
            answers.push(session.described_rows(sql, &[], &[parameter]).await);
        }
        answers
    })
}

fn expected(cases: &[Case<'_>]) -> Vec<Answer> {
    cases
        .iter()
        .map(|&(_, _, oid, value)| (vec![oid], vec![vec![Some(value.to_owned())]]))
        .collect()
}

#[test]
fn should_type_a_parameter_beside_an_aggregate_of_a_with_query() {
    // Arrange
    let cases = [
        (
            "WITH x AS (SELECT id FROM aggregated) SELECT coalesce(max(id), $1) FROM x",
            "7",
            23,
            "1",
        ),
        (
            "WITH x(k) AS (SELECT id FROM aggregated) SELECT coalesce($1, min(k)) FROM x",
            "7",
            23,
            "7",
        ),
    ];

    // Act
    let answers = answers(&cases);

    // Assert
    assert_eq!(answers, expected(&cases));
}

#[test]
fn should_type_a_parameter_by_the_result_of_each_aggregate() {
    // Arrange
    let cases = [
        ("SELECT coalesce(max(id), $1) FROM aggregated", "7", 23, "1"),
        (
            "SELECT coalesce(count(*), $1) FROM aggregated",
            "7",
            20,
            "1",
        ),
        ("SELECT coalesce(sum(id), $1) FROM aggregated", "7", 20, "1"),
        (
            "SELECT coalesce(sum(big), $1) FROM aggregated",
            "7",
            1700,
            "2",
        ),
        (
            "SELECT coalesce(avg(f), $1) FROM aggregated",
            "7",
            701,
            "2.5",
        ),
        ("SELECT coalesce(max(v), $1) FROM aggregated", "z", 25, "b"),
        ("SELECT max(id) = $1 FROM aggregated", "1", 23, "t"),
    ];

    // Act
    let answers = answers(&cases);

    // Assert
    assert_eq!(answers, expected(&cases));
}

#[test]
fn should_type_a_parameter_beside_a_column_of_a_with_query() {
    // Arrange
    let cases = [(
        "WITH x AS (SELECT id FROM aggregated) SELECT coalesce(id, $1) FROM x",
        "7",
        23,
        "1",
    )];

    // Act
    let answers = answers(&cases);

    // Assert
    assert_eq!(answers, expected(&cases));
}

#[test]
fn should_type_a_parameter_beside_an_aggregate_that_collects_values() {
    // Arrange
    let cases = [
        (
            "SELECT coalesce(string_agg(v, ','), $1) FROM aggregated",
            "z",
            25,
            "b",
        ),
        (
            "SELECT coalesce(string_agg(v, ','), $1) FROM aggregated WHERE id = 2",
            "z",
            25,
            "z",
        ),
        (
            "SELECT coalesce(array_agg(id), $1) FROM aggregated",
            "{7}",
            1007,
            "{1}",
        ),
        (
            "SELECT coalesce($1, array_agg(big)) FROM aggregated",
            "{7}",
            1016,
            "{7}",
        ),
        (
            "SELECT $1 = ANY(array_agg(id)) FROM aggregated",
            "1",
            23,
            "t",
        ),
        (
            "SELECT array_position(array_agg(id), $1) FROM aggregated",
            "1",
            23,
            "1",
        ),
    ];

    // Act
    let answers = answers(&cases);

    // Assert
    assert_eq!(answers, expected(&cases));
}
