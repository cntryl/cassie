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

/// Rows with a NULL field, read as a table, a view, a `WITH` query or a derived
/// table, of which only the last three have no identity of their own.
fn derived_fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE a (id INT, v INT)",
            "INSERT INTO a VALUES (1, 1), (2, NULL)",
            "CREATE VIEW av AS SELECT * FROM a",
        ],
    )
}

fn integers(rows: &[&[Option<i64>]]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| {
            row.iter()
                .map(|value| value.map_or(Value::Null, Value::Int64))
                .collect()
        })
        .collect()
}

/// The numbers of a row, and the truth values after them.
type Flagged<'row> = (&'row [Option<i64>], &'row [Option<bool>]);

fn flags(rows: &[Flagged<'_>]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|(keys, truths)| {
            keys.iter()
                .map(|key| key.map_or(Value::Null, Value::Int64))
                .chain(
                    truths
                        .iter()
                        .map(|truth| truth.map_or(Value::Null, Value::Bool)),
                )
                .collect()
        })
        .collect()
}

#[test]
fn should_match_a_derived_row_with_a_null_field_on_an_outer_join() {
    // Arrange
    let fixture = derived_fixture("whole_row_outer_match");
    let paired = integers(&[&[Some(1), Some(1)], &[Some(2), Some(2)]]);
    let cases = [
        (
            "SELECT x.id, y.id FROM av x LEFT JOIN av y ON x = y ORDER BY 1, 2",
            paired.clone(),
        ),
        (
            "WITH c AS (SELECT * FROM a) \
             SELECT x.id, y.id FROM c x LEFT JOIN c y ON x = y ORDER BY 1, 2",
            paired.clone(),
        ),
        (
            "SELECT x.id, y.id FROM a x LEFT JOIN (SELECT * FROM a) y ON x = y ORDER BY 1, 2",
            paired.clone(),
        ),
        (
            "SELECT x.id, y.id FROM (SELECT * FROM a) x RIGHT JOIN a y ON x = y ORDER BY 1, 2",
            paired.clone(),
        ),
        (
            "SELECT a.id, av.id FROM a LEFT JOIN av ON av = a ORDER BY 1, 2",
            paired.clone(),
        ),
        (
            "SELECT q.id, a.id FROM (SELECT * FROM a) q RIGHT JOIN a ON q = a ORDER BY 1, 2",
            paired,
        ),
        (
            "SELECT x.id, y.id FROM (SELECT * FROM a) x \
             FULL JOIN (SELECT * FROM a WHERE id > 1) y ON x = y ORDER BY 1, 2",
            integers(&[&[Some(1), None], &[Some(2), Some(2)]]),
        ),
        (
            "SELECT x.id, y.id FROM (SELECT * FROM a) x \
             LEFT JOIN (SELECT * FROM a) y ON x < y ORDER BY 1, 2",
            integers(&[&[Some(1), Some(2)], &[Some(2), None]]),
        ),
    ];

    // Act
    let results = cases.clone().map(|(sql, _)| fixture.rows(sql));

    // Assert
    for ((sql, expected), rows) in cases.into_iter().zip(results) {
        assert_eq!(rows, expected, "{sql}");
    }
}

#[test]
fn should_compare_derived_rows_that_an_outer_join_finds_as_values() {
    // Arrange
    let fixture = derived_fixture("whole_row_outer_values");

    // Act
    let left = fixture.rows(
        "SELECT x.id, y.id, x = y, x <> y, x IS DISTINCT FROM y, x IS NOT DISTINCT FROM y, \
         x < y, x >= y FROM (SELECT * FROM a) x \
         LEFT JOIN (SELECT * FROM a) y ON y.id = x.id AND y.id < 2 ORDER BY 1",
    );
    let full = fixture.rows(
        "SELECT x.id, y.id, x = y, x IS DISTINCT FROM y FROM (SELECT * FROM a) x \
         FULL JOIN (SELECT * FROM a) y ON y.id = x.id AND y.id > 5 ORDER BY 1, 2",
    );

    // Assert
    let matched: [Option<bool>; 6] = [
        Some(true),
        Some(false),
        Some(false),
        Some(true),
        Some(false),
        Some(true),
    ];
    let missed: [Option<bool>; 6] = [None, None, Some(true), Some(false), None, None];
    assert_eq!(
        left,
        flags(&[(&[Some(1), Some(1)], &matched), (&[Some(2), None], &missed)])
    );
    let apart: [Option<bool>; 2] = [None, Some(true)];
    assert_eq!(
        full,
        flags(&[
            (&[Some(1), None], &apart),
            (&[Some(2), None], &apart),
            (&[None, Some(1)], &apart),
            (&[None, Some(2)], &apart),
        ])
    );
}

#[test]
fn should_filter_on_derived_rows_after_an_outer_join() {
    // Arrange
    let fixture = derived_fixture("whole_row_outer_filters");
    let paired = integers(&[&[Some(1), Some(1)], &[Some(2), Some(2)]]);
    let cases = [
        (
            "SELECT x.id, y.id FROM av x LEFT JOIN av y ON x.id = y.id WHERE x = y ORDER BY 1",
            paired.clone(),
        ),
        (
            "WITH c AS (SELECT * FROM a) SELECT x.id, y.id FROM c x \
             LEFT JOIN c y ON x.id = y.id WHERE NOT (x <> y) ORDER BY 1",
            paired,
        ),
        (
            "SELECT x.id, y.id FROM a x LEFT JOIN (SELECT * FROM a) y ON y.id = x.id + 1 \
             WHERE x < y ORDER BY 1",
            integers(&[&[Some(1), Some(2)]]),
        ),
        (
            "SELECT x.id FROM (SELECT * FROM a) x LEFT JOIN (SELECT * FROM a) y \
             ON x.id = y.id GROUP BY x.id HAVING bool_and(x = y) ORDER BY 1",
            integers(&[&[Some(1)], &[Some(2)]]),
        ),
        (
            "SELECT count(*) FILTER (WHERE x = y), count(*) FROM (SELECT * FROM a) x \
             LEFT JOIN (SELECT * FROM a) y ON x.id = y.id",
            integers(&[&[Some(2), Some(2)]]),
        ),
    ];

    // Act
    let results = cases.clone().map(|(sql, _)| fixture.rows(sql));

    // Assert
    for ((sql, expected), rows) in cases.into_iter().zip(results) {
        assert_eq!(rows, expected, "{sql}");
    }
}

#[test]
fn should_refuse_a_derived_row_that_an_earlier_join_may_not_find() {
    // Arrange
    let fixture = derived_fixture("whole_row_outer_chain");

    // Act
    let error = fixture.error(
        "SELECT count(*) FROM (SELECT * FROM a) x \
         LEFT JOIN (SELECT * FROM a) y ON x.id = y.id \
         LEFT JOIN (SELECT * FROM a) z ON y = z",
    );

    // Assert
    assert_eq!(error.sql_state(), "0A000", "{error}");
}
