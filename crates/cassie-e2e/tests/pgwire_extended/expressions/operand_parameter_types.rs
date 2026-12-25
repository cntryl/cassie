//! An undeclared parameter in `NULLIF`, `array_position` or `= ANY` takes the
//! type of the other operand (#2303).

use super::support_wire_sessions::{with_wire_fixture, Rows, WireSession};

const SETUP: [&str; 2] = [
    "CREATE TABLE operand_parameters (id INT, flags BOOLEAN[], b BOOLEAN, s TEXT[])",
    "INSERT INTO operand_parameters VALUES (1, '{t,f}', TRUE, '{a,b}')",
];

async fn described(session: &mut WireSession, cases: &[(&str, &str)]) -> Vec<(Vec<i32>, Rows)> {
    let mut answers = Vec::with_capacity(cases.len());
    for &(sql, parameter) in cases {
        answers.push(session.described_rows(sql, &[], &[parameter]).await);
    }
    answers
}

fn answer(oid: i32, value: Option<&str>) -> (Vec<i32>, Rows) {
    (vec![oid], vec![vec![value.map(str::to_owned)]])
}

#[test]
fn should_type_a_parameter_compared_with_the_result_of_a_condition() {
    // Arrange
    let cases = [
        (
            "SELECT id FROM operand_parameters WHERE (id = 1) = ANY($1)",
            "{t}",
        ),
        (
            "SELECT id FROM operand_parameters WHERE (id > 0 AND b) = ANY($1)",
            "{t}",
        ),
        (
            "SELECT id FROM operand_parameters WHERE (flags @> '{t}') = ANY($1)",
            "{t}",
        ),
        (
            "UPDATE operand_parameters SET b = b WHERE (id = 1) = ANY($1) RETURNING id",
            "{t}",
        ),
    ];

    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for sql in SETUP {
            session.rows(sql).await;
        }

        // Act
        let answers = described(&mut session, &cases).await;

        // Assert
        for ((sql, _), found) in cases.iter().zip(&answers) {
            assert_eq!(found, &answer(1000, Some("1")), "{sql}");
        }
    });
}

#[test]
fn should_type_a_parameter_of_nullif_or_array_position() {
    // Arrange
    let cases = [
        ("SELECT NULLIF(b, $1) FROM operand_parameters", "t"),
        ("SELECT NULLIF($1, id) FROM operand_parameters", "1"),
        (
            "SELECT array_position(flags, $1) FROM operand_parameters",
            "t",
        ),
        (
            "SELECT array_positions(s, $1)::text FROM operand_parameters",
            "b",
        ),
        (
            "SELECT array_position($1, 2) FROM operand_parameters",
            "{1,2}",
        ),
        (
            "UPDATE operand_parameters SET b = b WHERE array_position(flags, $1) = 1 RETURNING id",
            "t",
        ),
        (
            "UPDATE operand_parameters SET b = b WHERE NULLIF(id, $1) IS NULL RETURNING id",
            "1",
        ),
    ];
    let expected = [
        answer(16, None),
        answer(23, None),
        answer(16, Some("1")),
        answer(25, Some("{2}")),
        answer(1007, Some("2")),
        answer(16, Some("1")),
        answer(23, Some("1")),
    ];

    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for sql in SETUP {
            session.rows(sql).await;
        }

        // Act
        let answers = described(&mut session, &cases).await;

        // Assert
        for (((sql, _), found), expected) in cases.iter().zip(&answers).zip(&expected) {
            assert_eq!(found, expected, "{sql}");
        }
    });
}

#[test]
fn should_search_a_char_array_for_a_parameter() {
    // Arrange
    let cases = [
        ("SELECT array_position(c, $1) FROM operand_chars", "bb", "2"),
        (
            "SELECT array_position(c, $1) FROM operand_chars",
            "bb ",
            "2",
        ),
        ("SELECT id FROM operand_chars WHERE $1 = ANY(c)", "a", "1"),
        (
            "UPDATE operand_chars SET id = id WHERE $1 = ANY(c) RETURNING id",
            "bb",
            "1",
        ),
    ];
    let arrays = [
        ("SELECT id FROM operand_chars WHERE c @> $1", "{a}", "1"),
        (
            "SELECT id FROM operand_chars WHERE $1 && c",
            "{x,\"bb \"}",
            "1",
        ),
    ];

    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session
            .rows("CREATE TABLE operand_chars (id INT, c CHAR(3)[])")
            .await;
        session
            .rows("INSERT INTO operand_chars VALUES (1, '{a,bb}')")
            .await;

        // Act
        let values = described(&mut session, &cases.map(|(sql, text, _)| (sql, text))).await;
        let whole = described(&mut session, &arrays.map(|(sql, text, _)| (sql, text))).await;

        // Assert
        assert_eq!(values, cases.map(|(_, _, value)| answer(1042, Some(value))));
        assert_eq!(whole, arrays.map(|(_, _, value)| answer(1014, Some(value))));
    });
}
