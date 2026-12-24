//! Parameters in every clause of `MERGE`, and in the sources, `WITH` lists and
//! row subqueries of the other writes.

use crate::support_wire_sessions::{with_wire_fixture, Rows};

const INT4: i32 = 23;
const INT8: i32 = 20;
const TEXT: i32 = 25;

struct Outcome {
    described: Vec<i32>,
    returned: Rows,
    held: Rows,
}

/// Runs one write against `held` (1, 2, 3) and `src` (1, 2, 4).
fn run(sql: &'static str, declared: &'static [i32], parameters: &'static [&str]) -> Outcome {
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for statement in [
            "CREATE TABLE held (id INT PRIMARY KEY, v INT, t TEXT)",
            "CREATE TABLE src (id INT PRIMARY KEY, v INT, t TEXT)",
            "INSERT INTO held VALUES (1, 10, 'a'), (2, 20, 'b'), (3, 30, 'c')",
            "INSERT INTO src VALUES (1, 100, 'x'), (2, 200, 'y'), (4, 400, 'z')",
        ] {
            session.rows(statement).await;
        }
        let (described, returned) = session.described_rows(sql, declared, parameters).await;
        let held = session.rows("SELECT id, v, t FROM held ORDER BY id").await;
        Outcome {
            described,
            returned,
            held,
        }
    })
}

/// Rows written as `id:v:t`.
fn rows(text: &str) -> Rows {
    text.split(' ')
        .map(|row| row.split(':').map(|value| Some(value.to_owned())).collect())
        .collect()
}

type Case = (
    &'static str,
    &'static [&'static str],
    &'static [i32],
    &'static str,
);

fn run_all(cases: &[Case]) -> Vec<Outcome> {
    cases
        .iter()
        .map(|(sql, parameters, _, _)| run(sql, &[], parameters))
        .collect()
}

fn assert_writes(cases: &[Case], outcomes: Vec<Outcome>) {
    for ((sql, _, types, held), outcome) in cases.iter().zip(outcomes) {
        assert_eq!(
            (outcome.described, outcome.held),
            (types.to_vec(), rows(held)),
            "{sql}"
        );
    }
}

#[test]
fn should_type_an_undeclared_parameter_in_every_clause_of_merge() {
    // Arrange
    let cases: [Case; 7] = [
        (
            "MERGE INTO held USING src ON src.id = held.id \
             WHEN MATCHED AND held.id = $1 THEN UPDATE SET v = $2",
            &["1", "3"],
            &[INT4, INT4],
            "1:3:a 2:20:b 3:30:c",
        ),
        (
            "MERGE INTO held USING (SELECT * FROM src WHERE id = $1) s ON s.id = held.id \
             WHEN MATCHED THEN UPDATE SET v = s.v",
            &["2"],
            &[INT4],
            "1:10:a 2:200:b 3:30:c",
        ),
        (
            "MERGE INTO held h USING src s ON s.id = h.id AND s.v > $1 \
             WHEN MATCHED THEN UPDATE SET t = $2 \
             WHEN NOT MATCHED AND s.id = $3 THEN INSERT (id, v, t) VALUES (s.id, $4, $5)",
            &["150", "m", "4", "44", "n"],
            &[INT4, TEXT, INT4, INT4, TEXT],
            "1:10:a 2:20:m 3:30:c 4:44:n",
        ),
        (
            "MERGE INTO held USING src ON src.id = held.id \
             WHEN NOT MATCHED THEN INSERT VALUES (src.id + $1, $2, $3)",
            &["5", "7", "q"],
            &[INT4, INT4, TEXT],
            "1:10:a 2:20:b 3:30:c 9:7:q",
        ),
        (
            "MERGE INTO held USING src ON src.id = held.id \
             WHEN NOT MATCHED BY SOURCE AND held.v > $1 THEN DELETE",
            &["5"],
            &[INT4],
            "1:10:a 2:20:b",
        ),
        (
            "MERGE INTO held USING src ON src.id = held.id \
             WHEN MATCHED THEN UPDATE SET (v, t) = (SELECT v, t FROM src WHERE id = $1)",
            &["4"],
            &[INT4],
            "1:400:z 2:400:z 3:30:c",
        ),
        (
            "WITH w AS (SELECT * FROM src WHERE id = $1) \
             MERGE INTO held USING w ON w.id = held.id \
             WHEN MATCHED THEN UPDATE SET v = w.v + $2",
            &["1", "5"],
            &[INT4, INT4],
            "1:105:a 2:20:b 3:30:c",
        ),
    ];

    // Act
    let outcomes = run_all(&cases);

    // Assert
    assert_writes(&cases, outcomes);
}

#[test]
fn should_type_an_undeclared_parameter_in_returning_of_merge() {
    // Arrange
    let sql = "MERGE INTO held USING src ON src.id = held.id \
               WHEN MATCHED THEN UPDATE SET v = held.v + $1 RETURNING held.id, held.v + $2";

    // Act
    let outcome = run(sql, &[], &["1", "2"]);

    // Assert
    assert_eq!(outcome.described, vec![INT4, INT4]);
    assert_eq!(
        outcome.returned,
        vec![
            vec![Some("1".to_owned()), Some("13".to_owned())],
            vec![Some("2".to_owned()), Some("23".to_owned())],
        ]
    );
}

#[test]
fn should_run_merge_with_declared_parameter_types() {
    // Arrange
    let sql = "MERGE INTO held USING src ON src.id = held.id \
               WHEN MATCHED AND held.id = $1 THEN UPDATE SET v = $2";

    // Act
    let outcome = run(sql, &[INT8, INT4], &["1", "3"]);

    // Assert
    assert_eq!(outcome.described, vec![INT8, INT4]);
    assert_eq!(outcome.held, rows("1:3:a 2:20:b 3:30:c"));
}

#[test]
fn should_type_a_parameter_in_the_sources_of_other_writes() {
    // Arrange
    let cases: [Case; 8] = [
        (
            "UPDATE held SET v = s.v FROM (SELECT * FROM src WHERE id = $1) s \
             WHERE s.id = held.id",
            &["1"],
            &[INT4],
            "1:100:a 2:20:b 3:30:c",
        ),
        (
            "DELETE FROM held USING (SELECT * FROM src WHERE v = $1) s WHERE s.id = held.id",
            &["200"],
            &[INT4],
            "1:10:a 3:30:c",
        ),
        (
            "WITH w AS (SELECT * FROM src WHERE id = $1) \
             UPDATE held SET v = w.v FROM w WHERE w.id = held.id",
            &["2"],
            &[INT4],
            "1:10:a 2:200:b 3:30:c",
        ),
        (
            "WITH w AS (SELECT * FROM src WHERE id = $1) \
             DELETE FROM held USING w WHERE w.id = held.id",
            &["2"],
            &[INT4],
            "1:10:a 3:30:c",
        ),
        (
            "WITH d AS (DELETE FROM src WHERE id = $1 RETURNING id) \
             INSERT INTO held VALUES (50, 1, 'k')",
            &["4"],
            &[INT4],
            "1:10:a 2:20:b 3:30:c 50:1:k",
        ),
        (
            "UPDATE held SET (v, t) = (SELECT v, t FROM src WHERE id = $1) WHERE id = $2",
            &["1", "3"],
            &[INT4, INT4],
            "1:10:a 2:20:b 3:100:x",
        ),
        (
            "UPDATE held SET (v, t) = (SELECT v, t FROM src WHERE id = $1) WHERE id = 1",
            &["2"],
            &[INT4],
            "1:200:y 2:20:b 3:30:c",
        ),
        (
            "INSERT INTO held VALUES (3, 1, 'z') ON CONFLICT (id) \
             DO UPDATE SET (v, t) = (SELECT v, t FROM src WHERE id = $1)",
            &["2"],
            &[INT4],
            "1:10:a 2:20:b 3:200:y",
        ),
    ];

    // Act
    let outcomes = run_all(&cases);

    // Assert
    assert_writes(&cases, outcomes);
}

#[test]
fn should_prepare_merge_as_a_session_statement() {
    // Arrange
    let statements = [
        "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
        "INSERT INTO held VALUES (1, 10)",
        "PREPARE change AS MERGE INTO held USING (SELECT 1 AS id) s ON s.id = held.id \
         WHEN MATCHED AND held.id = $1 THEN UPDATE SET v = $2",
        "EXECUTE change (1, 3)",
    ];

    // Act
    let held = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for statement in statements {
            session.rows(statement).await;
        }
        session.rows("SELECT id, v FROM held").await
    });

    // Assert
    assert_eq!(held, rows("1:3"));
}

#[test]
fn should_type_a_parameter_in_the_select_list_of_an_insert() {
    // Arrange
    let cases: [Case; 9] = [
        (
            "INSERT INTO held (id, v, t) SELECT $1, v, $2 FROM src WHERE id = 1",
            &["77", "n"],
            &[INT4, TEXT],
            "1:10:a 2:20:b 3:30:c 77:100:n",
        ),
        (
            "INSERT INTO held SELECT $1, $2, $3",
            &["40", "41", "k"],
            &[INT4, INT4, TEXT],
            "1:10:a 2:20:b 3:30:c 40:41:k",
        ),
        (
            "INSERT INTO held (t, id, v) SELECT $1, $2, v FROM src WHERE id = 2",
            &["r", "50"],
            &[TEXT, INT4],
            "1:10:a 2:20:b 3:30:c 50:200:r",
        ),
        (
            "WITH w AS (SELECT * FROM src WHERE id = $1) \
             INSERT INTO held (id, v, t) SELECT $2, v, t FROM w",
            &["4", "78"],
            &[INT4, INT4],
            "1:10:a 2:20:b 3:30:c 78:400:z",
        ),
        (
            "INSERT INTO held (id, v, t) SELECT $1, v, t FROM src WHERE id = $1",
            &["4"],
            &[INT4],
            "1:10:a 2:20:b 3:30:c 4:400:z",
        ),
        (
            "INSERT INTO held (id, v, t) SELECT $1, v, t FROM src WHERE id = 1 \
             ON CONFLICT (id) DO UPDATE SET v = $2",
            &["2", "7"],
            &[INT4, INT4],
            "1:10:a 2:7:b 3:30:c",
        ),
        (
            "WITH a AS (INSERT INTO held (id, v, t) SELECT $1, v, t FROM src \
             WHERE id = 1 RETURNING id) SELECT id FROM a",
            &["60"],
            &[INT4],
            "1:10:a 2:20:b 3:30:c 60:100:x",
        ),
        (
            "INSERT INTO held (id, v, t) (SELECT $1, $2, $3)",
            &["50", "51", "p"],
            &[INT4, INT4, TEXT],
            "1:10:a 2:20:b 3:30:c 50:51:p",
        ),
        (
            "INSERT INTO held (id, v, t) WITH w AS (SELECT * FROM src WHERE id = $1) \
             SELECT $2, v, t FROM w",
            &["4", "78"],
            &[INT4, INT4],
            "1:10:a 2:20:b 3:30:c 78:400:z",
        ),
    ];

    // Act
    let outcomes = run_all(&cases);

    // Assert
    assert_writes(&cases, outcomes);
}
