//! Every part of a write reads the tables as they were before the statement,
//! also the `RETURNING` list of an upsert.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

/// Statements run before a write in its transaction, the write, and the
/// `(id, sum(v))` rows of its `RETURNING` list.
type Case = (&'static [&'static str], &'static str, &'static [(i64, i64)]);

/// Each write with the rows of its `RETURNING` list.
type Returned = Vec<(&'static str, Vec<(i64, i64)>)>;

const RETURNING: &str = "RETURNING id, CAST((SELECT sum(v) FROM held) AS BIGINT)";

fn held(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE held (id INT PRIMARY KEY, v BIGINT)",
            "INSERT INTO held VALUES (1, 10), (2, 20), (5, 50)",
        ],
    )
}

/// The `RETURNING` rows of `write` on a fresh table.
fn returned(number: usize, before: &[&str], write: &str) -> Vec<(i64, i64)> {
    let fixture = held(&format!("upsert_statement_view_{number}"));
    for statement in before {
        fixture.execute(statement).expect(statement);
    }
    let mut rows = fixture
        .rows(&format!("{write} {RETURNING}"))
        .into_iter()
        .map(|row| match row.as_slice() {
            [Value::Int64(id), Value::Int64(sum)] => (*id, *sum),
            other => panic!("unexpected row of {write}: {other:?}"),
        })
        .collect::<Vec<_>>();
    rows.sort_unstable();
    rows
}

/// What the writes of `cases` returned, beside what they should return.
fn check(cases: &[Case]) -> (Returned, Returned) {
    let actual = cases
        .iter()
        .enumerate()
        .map(|(number, (before, write, _))| (*write, returned(number, before, write)))
        .collect();
    let expected = cases
        .iter()
        .map(|(_, write, rows)| (*write, rows.to_vec()))
        .collect();
    (actual, expected)
}

#[test]
fn should_show_the_returning_list_of_an_upsert_the_table_as_the_statement_began() {
    // Arrange
    let cases: [Case; 6] = [
        (
            &[],
            "INSERT INTO held VALUES (1, 11), (2, 21) \
             ON CONFLICT (id) DO UPDATE SET v = excluded.v",
            &[(1, 80), (2, 80)],
        ),
        (
            &[],
            "INSERT INTO held VALUES (1, 5), (9, 90) ON CONFLICT (id) DO NOTHING",
            &[(9, 80)],
        ),
        (
            &[],
            "INSERT INTO held VALUES (3, 5), (9, 90) ON CONFLICT DO NOTHING",
            &[(3, 80), (9, 80)],
        ),
        (
            &[],
            "INSERT INTO held SELECT id, v + 1 FROM held WHERE id < 3 \
             ON CONFLICT (id) DO UPDATE SET v = excluded.v",
            &[(1, 80), (2, 80)],
        ),
        (
            &[],
            "INSERT INTO held VALUES (1, 11), (2, 21) \
             ON CONFLICT (id) DO UPDATE SET (v) = (SELECT excluded.v + 0)",
            &[(1, 80), (2, 80)],
        ),
        (
            &["BEGIN", "UPDATE held SET v = 15 WHERE id = 1"],
            "INSERT INTO held VALUES (1, 11), (2, 21) \
             ON CONFLICT (id) DO UPDATE SET v = excluded.v",
            &[(1, 85), (2, 85)],
        ),
    ];

    // Act
    let (actual, expected) = check(&cases);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_show_the_returning_list_of_other_writes_the_table_as_the_statement_began() {
    // Arrange
    let cases: [Case; 3] = [
        (
            &[],
            "UPDATE held SET v = v + 1 WHERE id < 3",
            &[(1, 80), (2, 80)],
        ),
        (&[], "DELETE FROM held WHERE id < 3", &[(1, 80), (2, 80)]),
        (
            &[],
            "MERGE INTO held USING (VALUES (1, 11), (2, 21)) AS s(k, w) ON held.id = s.k \
             WHEN MATCHED THEN UPDATE SET v = s.w",
            &[(1, 80), (2, 80)],
        ),
    ];

    // Act
    let (actual, expected) = check(&cases);

    // Assert
    assert_eq!(actual, expected);
}
