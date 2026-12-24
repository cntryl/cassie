//! Parentheses around a join in `FROM` only group it.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn join_fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
            "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
            "INSERT INTO held VALUES (1, 6), (2, 7)",
            "INSERT INTO src VALUES (1, 1), (3, 3)",
        ],
    )
}

/// The rows of `values`, where 0 stands for NULL.
fn rows(values: &[&[i64]]) -> Vec<Vec<Value>> {
    values
        .iter()
        .map(|row| {
            row.iter()
                .map(|value| match value {
                    0 => Value::Null,
                    value => Value::Int64(*value),
                })
                .collect()
        })
        .collect()
}

#[test]
fn should_read_a_parenthesized_join_as_the_join_it_holds() {
    // Arrange
    let fixture = join_fixture("parenthesized_joins");
    let cases = [
        (
            "SELECT x.v, y.v FROM (held x JOIN src y ON y.id = x.id) ORDER BY 1",
            rows(&[&[6, 1]]),
        ),
        (
            "SELECT held.v, src.v FROM (held JOIN src ON src.id = held.id)",
            rows(&[&[6, 1]]),
        ),
        (
            "SELECT x.v, y.v FROM (held AS x JOIN src AS y ON y.id = x.id)",
            rows(&[&[6, 1]]),
        ),
        (
            "SELECT x.v, y.v, z.v FROM \
             ((held x JOIN src y ON y.id = x.id) JOIN src z ON z.id = y.id)",
            rows(&[&[6, 1, 1]]),
        ),
        (
            "SELECT x.v, y.v, z.v FROM \
             (held x JOIN (src y JOIN src z ON z.id = y.id) ON y.id = x.id)",
            rows(&[&[6, 1, 1]]),
        ),
        (
            "SELECT x.v, y.v, z.v FROM held z \
             LEFT JOIN (held x JOIN src y ON y.id = x.id) ON x.id = z.id ORDER BY z.id",
            rows(&[&[6, 1, 6], &[0, 0, 7]]),
        ),
        (
            "SELECT x.v, z.v FROM (held x JOIN src y ON y.id = x.id) \
             RIGHT JOIN src z ON z.id = x.id ORDER BY z.id",
            rows(&[&[6, 1], &[0, 3]]),
        ),
        (
            "SELECT x.v, y.v FROM ((held x LEFT JOIN src y ON y.id = x.id)) ORDER BY x.id",
            rows(&[&[6, 1], &[7, 0]]),
        ),
        ("SELECT count(*) FROM (held CROSS JOIN src)", rows(&[&[4]])),
        (
            "SELECT count(*) FROM held, (held x JOIN src y ON y.id = x.id)",
            rows(&[&[2]]),
        ),
        (
            "SELECT * FROM (held x JOIN src y ON y.id = x.id)",
            rows(&[&[1, 6, 1, 1]]),
        ),
        (
            "SELECT x.v FROM (held x JOIN src y USING (id))",
            rows(&[&[6]]),
        ),
    ];

    // Act
    let results = cases.clone().map(|(sql, _)| {
        fixture
            .execute(sql)
            .map(|result| result.rows().to_vec())
            .map_err(|error| error.to_string())
    });

    // Assert
    for ((sql, expected), result) in cases.into_iter().zip(results) {
        assert_eq!(result, Ok(expected), "{sql}");
    }
}

#[test]
fn should_accept_a_parenthesized_join_as_an_update_source() {
    // Arrange
    let fixture = join_fixture("parenthesized_join_update");

    // Act
    let updated = fixture.execute(
        "UPDATE held SET v = y.v + 100 FROM (src y JOIN src z ON z.id = y.id) \
         WHERE held.id = y.id",
    );
    let held = fixture.rows("SELECT id, v FROM held ORDER BY id");

    // Assert
    assert!(updated.is_ok(), "{updated:?}");
    assert_eq!(held, rows(&[&[1, 101], &[2, 7]]));
}

#[test]
fn should_refuse_parentheses_that_group_no_join() {
    // Arrange
    let fixture = join_fixture("parenthesized_join_refused");

    // Act
    let relation = fixture.error("SELECT * FROM (held)");
    let aliased = fixture.error("SELECT * FROM (held x JOIN src y ON y.id = x.id) j");

    // Assert
    assert_eq!(relation.sql_state(), "42601", "{relation}");
    assert_eq!(aliased.sql_state(), "0A000", "{aliased}");
}
