//! A query at any depth inside `SET (a, b) = (SELECT ...)` can name the row
//! being written, as one inside `SET a = (SELECT ...)` can.

use cassie::types::Value;

use super::support_sql_fixture::sql_fixture;

/// A write and the `(v, w)` of `held` after it, in the order of `id`.
type Case = (&'static str, [(i64, i64); 2]);

/// The rows of `held` after each write.
type Held = Vec<(&'static str, Vec<(i64, i64)>)>;

fn held_after(number: usize, write: &str) -> Vec<(i64, i64)> {
    let fixture = sql_fixture(
        &format!("row_assignment_outer_names_{number}"),
        &[
            "CREATE TABLE held (id INT PRIMARY KEY, v INT, w INT)",
            "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
            "INSERT INTO held VALUES (1, 10, 1), (2, 20, 2)",
            "INSERT INTO src VALUES (1, 100), (2, 200)",
        ],
    );
    if let Err(error) = fixture.execute(write) {
        panic!("write failed: {write}: {error}");
    }
    fixture
        .rows("SELECT v, w FROM held ORDER BY id")
        .into_iter()
        .map(|row| match row.as_slice() {
            [Value::Int64(v), Value::Int64(w)] => (*v, *w),
            other => panic!("unexpected row after {write}: {other:?}"),
        })
        .collect()
}

/// What `held` holds after the writes of `cases`, beside what it should.
fn check(cases: &[Case]) -> (Held, Held) {
    let actual = cases
        .iter()
        .enumerate()
        .map(|(number, (write, _))| (*write, held_after(number, write)))
        .collect();
    let expected = cases
        .iter()
        .map(|(write, rows)| (*write, rows.to_vec()))
        .collect();
    (actual, expected)
}

#[test]
fn should_read_the_updated_row_from_a_query_inside_a_row_assignment() {
    // Arrange
    let cases: [Case; 8] = [
        (
            "UPDATE held SET (v) = (SELECT s.v FROM src s WHERE s.id = \
             (SELECT max(x.id) FROM src x WHERE x.id = held.id))",
            [(100, 1), (200, 2)],
        ),
        (
            "UPDATE held SET (v, w) = (SELECT s.v + 1, s.id + 10 FROM src s WHERE s.id = \
             (SELECT max(x.id) FROM src x WHERE x.id = held.id))",
            [(101, 11), (201, 12)],
        ),
        (
            "UPDATE held AS h SET (v) = (SELECT s.v FROM src s WHERE s.id = \
             (SELECT max(x.id) FROM src x WHERE x.id = h.id))",
            [(100, 1), (200, 2)],
        ),
        (
            "UPDATE held SET (v) = (SELECT d.v FROM \
             (SELECT s.v FROM src s WHERE s.id = held.id) d)",
            [(100, 1), (200, 2)],
        ),
        (
            "UPDATE held SET (v) = (SELECT s.v FROM src s WHERE s.id = \
             (SELECT max(x.id) FROM src x WHERE x.id = \
             (SELECT min(y.id) FROM src y WHERE y.id = held.id)))",
            [(100, 1), (200, 2)],
        ),
        (
            "UPDATE held SET (v) = (SELECT s.v FROM src s WHERE s.id = \
             (SELECT max(x.id) FROM src x WHERE x.id = w))",
            [(100, 1), (200, 2)],
        ),
        (
            "UPDATE held SET (v, w) = \
             (SELECT (SELECT max(x.v) FROM src x WHERE x.id = held.id), 3)",
            [(100, 3), (200, 3)],
        ),
        (
            "UPDATE held SET (v) = (SELECT s.v FROM src s WHERE s.id = \
             (SELECT max(x.id) FROM src x WHERE x.id = held.id) \
             UNION ALL SELECT s.v FROM src s WHERE s.id = 0)",
            [(100, 1), (200, 2)],
        ),
    ];

    // Act
    let (actual, expected) = check(&cases);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_read_the_written_row_from_a_query_inside_an_upsert_or_merge_assignment() {
    // Arrange
    let cases: [Case; 4] = [
        (
            "INSERT INTO held VALUES (1, 5, 5) ON CONFLICT (id) DO UPDATE SET (v) = \
             (SELECT s.v FROM src s WHERE s.id = \
             (SELECT max(x.id) FROM src x WHERE x.id = held.id))",
            [(100, 1), (20, 2)],
        ),
        (
            "INSERT INTO held VALUES (2, 5, 7) ON CONFLICT (id) DO UPDATE SET (v, w) = \
             (SELECT s.v, excluded.w FROM src s WHERE s.id = \
             (SELECT max(x.id) FROM src x WHERE x.id = excluded.id))",
            [(10, 1), (200, 7)],
        ),
        (
            "MERGE INTO held USING src ON src.id = held.id WHEN MATCHED THEN UPDATE SET (v) = \
             (SELECT s.v FROM src s WHERE s.id = \
             (SELECT max(x.id) FROM src x WHERE x.id = held.id))",
            [(100, 1), (200, 2)],
        ),
        (
            "MERGE INTO held USING src ON src.id = held.id WHEN MATCHED THEN UPDATE SET (v) = \
             (SELECT s.v FROM src s WHERE s.id = \
             (SELECT max(x.id) FROM src x WHERE x.id = src.id))",
            [(100, 1), (200, 2)],
        ),
    ];

    // Act
    let (actual, expected) = check(&cases);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_keep_the_values_of_row_assignments_that_work_without_inner_queries() {
    // Arrange
    let cases: [Case; 3] = [
        (
            "UPDATE held SET v = (SELECT s.v FROM src s WHERE s.id = \
             (SELECT max(x.id) FROM src x WHERE x.id = held.id))",
            [(100, 1), (200, 2)],
        ),
        (
            "UPDATE held SET (v) = (SELECT s.v FROM src s WHERE s.id = held.id)",
            [(100, 1), (200, 2)],
        ),
        (
            "UPDATE held SET (v) = (SELECT (SELECT max(x.v) FROM src x))",
            [(200, 1), (200, 2)],
        ),
    ];

    // Act
    let (actual, expected) = check(&cases);

    // Assert
    assert_eq!(actual, expected);
}
