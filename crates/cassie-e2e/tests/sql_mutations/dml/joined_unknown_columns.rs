//! A name in a write means a column of the relation it names. A column that
//! relation does not have, or a relation the clause cannot see, refuses the
//! statement and changes nothing (#2219). The expected values are those of
//! PostgreSQL 18.6.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: [&str; 7] = [
    "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE nov (id INT PRIMARY KEY, w INT)",
    "CREATE TABLE plain (k INT, w INT)",
    "CREATE VIEW seen AS SELECT id FROM nov",
    "INSERT INTO nov VALUES (1, 7), (2, 8)",
    "INSERT INTO plain VALUES (1, 70), (3, 90)",
    "INSERT INTO held VALUES (1, 1), (2, 2), (3, 3)",
];

const UNKNOWN: [&str; 20] = [
    "DELETE FROM held USING nov y WHERE held.id = y.id AND y.v > 0",
    "UPDATE held SET v = y.v + 100 FROM nov y WHERE held.id = y.id",
    "MERGE INTO held USING nov y ON held.id = y.id WHEN MATCHED AND y.v = 1 THEN DELETE",
    "DELETE FROM held USING nov y WHERE held.id = y.id AND y.nope > 0",
    "UPDATE held SET v = y.w FROM nov y WHERE held.id = y.id RETURNING y.v",
    "MERGE INTO held USING nov y ON held.id = y.v WHEN MATCHED THEN DELETE",
    "MERGE INTO held USING plain y ON held.id = y.k WHEN NOT MATCHED THEN \
     INSERT VALUES (y.k, y.v)",
    "DELETE FROM held USING nov y WHERE held.id = y.id \
     AND EXISTS (SELECT 1 FROM plain z WHERE z.k = y.v)",
    "DELETE FROM held USING nov y WHERE held.id = y.id AND (SELECT count(y.v)) = 1",
    "DELETE FROM held USING (SELECT id FROM nov) y WHERE held.id = y.id AND y.v > 0",
    "DELETE FROM held USING seen y WHERE held.id = y.id AND y.v > 0",
    "WITH y AS (SELECT id FROM nov) DELETE FROM held USING y WHERE held.id = y.id AND y.v > 0",
    "UPDATE held SET v = y.id FROM generate_series(1, 2) y(id) \
     WHERE held.id = y.id AND y.v > 0",
    "DELETE FROM held USING nov y WHERE held.id = y.\"W\"",
    "UPDATE held SET v = held.w FROM nov y WHERE held.id = y.id",
    "UPDATE held SET v = nope FROM nov y WHERE held.id = y.id",
    "UPDATE held SET v = y.w FROM nov y WHERE held.id = y.id RETURNING nope",
    "UPDATE held SET v = y.w FROM nov y WHERE held.id = y.id RETURNING held.w",
    "UPDATE held SET v = y.w FROM nov y WHERE held.id = y.id \
     RETURNING WITH (OLD AS o) o.nope",
    "DELETE FROM held USING nov y, plain z WHERE held.id = y.id AND z.v > 0",
];

const UNKNOWN_WITHOUT_SOURCE: [&str; 6] = [
    "DELETE FROM held WHERE held.nope IS NULL",
    "DELETE FROM held WHERE nope IS NULL",
    "DELETE FROM held AS h WHERE h.nope IS NULL",
    "DELETE FROM held WHERE coalesce(nope, 0) = 0",
    "UPDATE held SET v = nope",
    "UPDATE held SET v = held.nope + 1",
];

/// The clause cannot see the relation: `NOT MATCHED` has no target row and
/// `NOT MATCHED BY SOURCE` has no source row. `held` is not the name of an
/// aliased target.
const UNSEEN: [(&str, &str); 7] = [
    (
        "MERGE INTO held USING nov y ON held.id = y.id \
         WHEN NOT MATCHED BY SOURCE THEN UPDATE SET v = y.w",
        "42P01",
    ),
    (
        "MERGE INTO held USING nov y ON held.id = y.id \
         WHEN NOT MATCHED BY SOURCE AND y.w IS NULL THEN DELETE",
        "42P01",
    ),
    (
        "MERGE INTO held USING nov y ON held.id = y.id \
         WHEN NOT MATCHED BY SOURCE AND w IS NULL THEN DELETE",
        "42703",
    ),
    (
        "MERGE INTO held USING plain y ON held.id = y.k + 100 \
         WHEN NOT MATCHED THEN INSERT VALUES (held.id, y.w)",
        "42P01",
    ),
    (
        "MERGE INTO held USING plain y ON held.id = y.k + 100 \
         WHEN NOT MATCHED THEN INSERT VALUES (y.k + 10, v)",
        "42703",
    ),
    (
        "DELETE FROM held h USING nov y WHERE h.id = y.id AND held.v > 0",
        "42P01",
    ),
    (
        "DELETE FROM held USING nov y WHERE held.id = y.id AND yy.w > 0 OR true",
        "42P01",
    ),
];

/// Writes that name real columns, the rows they leave in `held`.
const KNOWN: [(&str, &[&[i64]]); 8] = [
    (
        "UPDATE held SET v = y.w + held.v FROM nov y WHERE held.id = y.id AND w > 0",
        &[&[1, 8], &[2, 10], &[3, 3]],
    ),
    (
        "DELETE FROM held USING seen y WHERE held.id = y.id AND y.id = 1",
        &[&[2, 2], &[3, 3]],
    ),
    (
        "UPDATE held SET v = y.wx FROM (SELECT id, w AS wx FROM nov) y WHERE held.id = y.id",
        &[&[1, 7], &[2, 8], &[3, 3]],
    ),
    (
        "UPDATE held SET v = y FROM generate_series(1, 2) AS y WHERE held.id = y",
        &[&[1, 1], &[2, 2], &[3, 3]],
    ),
    (
        "UPDATE held SET v = y.W FROM nov y WHERE HELD.ID = Y.ID \
         AND EXISTS (SELECT 1 FROM plain z WHERE z.k = y.id AND z.w > y.w)",
        &[&[1, 7], &[2, 2], &[3, 3]],
    ),
    (
        "MERGE INTO held USING nov y ON held.id = y.id \
         WHEN MATCHED THEN UPDATE SET v = w \
         WHEN NOT MATCHED BY SOURCE AND v = 3 THEN DELETE",
        &[&[1, 7], &[2, 8]],
    ),
    (
        "MERGE INTO held USING plain y ON held.id = y.k + 100 \
         WHEN NOT MATCHED THEN INSERT VALUES (y.k + 10, w)",
        &[&[1, 1], &[2, 2], &[3, 3], &[11, 70], &[13, 90]],
    ),
    (
        "DELETE FROM held USING plain WHERE held.v = 1 AND plain.k = 1",
        &[&[2, 2], &[3, 3]],
    ),
];

const HELD: &str = "SELECT id, v FROM held ORDER BY id";

fn sorted(mut rows: Vec<Vec<Value>>) -> Vec<Vec<Value>> {
    rows.sort_by_key(|row| format!("{row:?}"));
    rows
}

fn ints(rows: &[&[i64]]) -> Vec<Vec<Value>> {
    rows.iter()
        .map(|row| row.iter().map(|value| Value::Int64(*value)).collect())
        .collect()
}

fn reset(fixture: &SqlFixture) {
    for sql in [
        "DELETE FROM held",
        "INSERT INTO held VALUES (1, 1), (2, 2), (3, 3)",
    ] {
        fixture
            .execute(sql)
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
}

/// The SQLSTATE of each statement and the rows of `held` after it.
fn refusals(
    fixture: &SqlFixture,
    statements: &[&'static str],
) -> Vec<(&'static str, String, Vec<Vec<Value>>)> {
    statements
        .iter()
        .map(|sql| {
            reset(fixture);
            let state = fixture.execute(sql).err().map_or_else(
                || "accepted".to_string(),
                |error| error.sql_state().to_string(),
            );
            (*sql, state, fixture.rows(HELD))
        })
        .collect()
}

fn unchanged(sql: &'static str, state: &str) -> (&'static str, String, Vec<Vec<Value>>) {
    (sql, state.to_string(), ints(&[&[1, 1], &[2, 2], &[3, 3]]))
}

#[test]
fn should_refuse_a_column_the_joined_source_does_not_have() {
    // Arrange
    let fixture = sql_fixture("unknown-joined-column", &SETUP);
    let expected = UNKNOWN.map(|sql| unchanged(sql, "42703"));

    // Act
    let outcomes = refusals(&fixture, &UNKNOWN);

    // Assert
    assert_eq!(outcomes.as_slice(), expected.as_slice());
}

#[test]
fn should_refuse_an_unknown_column_in_a_write_without_a_source() {
    // Arrange
    let fixture = sql_fixture("unknown-target-column", &SETUP);
    let expected = UNKNOWN_WITHOUT_SOURCE.map(|sql| unchanged(sql, "42703"));

    // Act
    let outcomes = refusals(&fixture, &UNKNOWN_WITHOUT_SOURCE);

    // Assert
    assert_eq!(outcomes.as_slice(), expected.as_slice());
}

#[test]
fn should_refuse_a_relation_the_clause_cannot_see() {
    // Arrange
    let fixture = sql_fixture("unseen-relation", &SETUP);
    let statements = UNSEEN.map(|(sql, _)| sql);
    let expected = UNSEEN.map(|(sql, state)| unchanged(sql, state));

    // Act
    let outcomes = refusals(&fixture, &statements);

    // Assert
    assert_eq!(outcomes.as_slice(), expected.as_slice());
}

#[test]
fn should_run_a_write_that_names_only_real_columns() {
    // Arrange
    let fixture = sql_fixture("known-joined-column", &SETUP);
    let expected = KNOWN.map(|(sql, rows)| (sql, ints(rows)));

    // Act
    let outcomes = KNOWN.map(|(sql, _)| {
        reset(&fixture);
        fixture
            .execute(sql)
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
        (sql, fixture.rows(HELD))
    });

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_read_the_row_identity_of_the_source_a_write_joins() {
    // Arrange
    let fixture = sql_fixture("joined-source-identity", &SETUP);
    let identities = fixture.rows("SELECT id FROM plain ORDER BY k");

    // Act
    let by_alias =
        fixture.rows("UPDATE held SET v = y.w FROM plain y WHERE held.id = y.k RETURNING y.id");
    let by_name =
        fixture.rows("DELETE FROM held USING plain WHERE held.id = plain.k RETURNING plain._id");

    // Assert
    assert_eq!(sorted(by_alias), sorted(identities.clone()));
    assert_eq!(sorted(by_name), sorted(identities));
}

#[test]
fn should_read_the_identity_of_a_target_without_an_id_column() {
    // Arrange
    let fixture = sql_fixture("joined-target-identity", &SETUP);

    // Act
    let returned = fixture.rows(
        "UPDATE plain SET w = 0 FROM nov y WHERE plain.k = y.id \
         RETURNING plain.id = plain._id",
    );
    let deleted = fixture.rows(
        "DELETE FROM plain USING generate_series(1, 3) AS g \
         WHERE plain.k = g AND plain.id IS NULL RETURNING k",
    );

    // Assert
    assert_eq!(returned, vec![vec![Value::Bool(true)]]);
    assert!(deleted.is_empty(), "deleted rows: {deleted:?}");
}
