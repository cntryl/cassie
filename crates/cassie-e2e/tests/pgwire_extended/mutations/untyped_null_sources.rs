//! A column of a subquery that is only a `NULL` has the type `text`, so a write
//! cannot store it in a column of another type (#2324). The answers are those
//! of `PostgreSQL` 18.6.

use crate::schema_twin_sources::{assert_held, in_both_orders, refused, run, HELD};
use crate::support_pgwire as wire;
use crate::support_wire_sessions::{text_rows, with_wire_fixture};

const JOINED: [&str; 9] = [
    "UPDATE held SET n = q.n FROM (SELECT 1 AS id, NULL AS n) q WHERE held.id = q.id",
    "UPDATE held SET n = q.n FROM (VALUES (2, NULL)) q(id, n) WHERE held.id = q.id",
    "UPDATE held SET n = m FROM cap, (SELECT NULL AS m) q WHERE held.id = cap.id",
    "WITH q AS (SELECT 1 AS id, NULL AS n) UPDATE held SET n = q.n FROM q WHERE held.id = q.id",
    "UPDATE held SET n = q.n FROM (SELECT * FROM (SELECT 1 AS id, NULL AS n) z) q WHERE held.id = q.id",
    "UPDATE held SET n = q.n FROM (SELECT 1 AS id, NULL AS n UNION ALL SELECT 2, NULL) q WHERE held.id = q.id",
    "UPDATE held SET n = q.n FROM cap JOIN (SELECT cap.id, z.n FROM cap, (SELECT NULL AS n) z) q ON q.id = cap.id WHERE held.id = q.id",
    "MERGE INTO held USING (SELECT 1 AS id, NULL AS n) q ON held.id = q.id WHEN MATCHED THEN UPDATE SET n = q.n",
    "MERGE INTO held USING (SELECT 9 AS id, NULL AS n) q ON held.id = q.id WHEN NOT MATCHED THEN INSERT (id, n) VALUES (q.id, q.n)",
];

const INSERTED: [&str; 7] = [
    "INSERT INTO held SELECT 9, n FROM (SELECT NULL AS n) q",
    "INSERT INTO held (n, id) SELECT q.n, 9 FROM (SELECT NULL AS n) q",
    "INSERT INTO held SELECT 9, q.* FROM (SELECT NULL AS n) q",
    "INSERT INTO held SELECT * FROM (SELECT 9, NULL) q",
    "INSERT INTO held SELECT * FROM (VALUES (9, NULL), (10, NULL)) q",
    "WITH q AS (SELECT 9 AS id, NULL AS n) INSERT INTO held SELECT id, n FROM q",
    "INSERT INTO held SELECT 9, (SELECT NULL)",
];

const SUBQUERIES: [&str; 6] = [
    "UPDATE held SET n = (SELECT NULL) WHERE id = 1",
    "UPDATE held SET n = (SELECT q.n FROM (SELECT NULL AS n) q) WHERE id = 1",
    "UPDATE held SET (n, id) = (SELECT q.n, 1 FROM (SELECT NULL AS n) q) WHERE id = 1",
    "INSERT INTO held VALUES (9, (SELECT NULL))",
    "INSERT INTO held VALUES (1, 5) ON CONFLICT (id) DO UPDATE SET n = (SELECT q.n FROM (SELECT NULL AS n) q)",
    "MERGE INTO held USING cap ON held.id = cap.id WHEN MATCHED THEN UPDATE SET (n, id) = (SELECT NULL, cap.id)",
];

/// Columns of `mixed` that hold no characters.
const TYPED: [&str; 6] = ["b", "d", "j", "a", "f", "m"];

/// Each case is a write and the rows of `held` after it, with `-` for `NULL`.
const STORED: [(&str, &str); 13] = [
    ("INSERT INTO held SELECT 9, NULL", "1:1 2:2 3:3 4:4 9:-"),
    ("INSERT INTO held SELECT id + 10, NULL FROM cap ORDER BY id LIMIT 1", "1:1 2:2 3:3 4:4 11:-"),
    ("INSERT INTO held SELECT 9, NULL UNION ALL SELECT 10, 4", "1:1 2:2 3:3 4:4 9:- 10:4"),
    ("INSERT INTO held VALUES (9, NULL), (10, NULL)", "1:1 2:2 3:3 4:4 9:- 10:-"),
    ("INSERT INTO held SELECT * FROM (VALUES (9, NULL), (10, 4)) q", "1:1 2:2 3:3 4:4 9:- 10:4"),
    ("INSERT INTO held SELECT 9, n FROM (SELECT NULL::int AS n) q", "1:1 2:2 3:3 4:4 9:-"),
    ("UPDATE held SET n = NULL FROM cap WHERE held.id = cap.id", "1:- 2:- 3:- 4:4"),
    ("UPDATE held SET n = q.n::int FROM (SELECT 1 AS id, NULL AS n) q WHERE held.id = q.id", "1:- 2:2 3:3 4:4"),
    ("UPDATE held SET n = q.n FROM (VALUES (2, NULL), (1, 5)) q(id, n) WHERE held.id = q.id", "1:5 2:- 3:3 4:4"),
    ("UPDATE held SET n = q.n FROM (SELECT 1 AS id, NULL AS n UNION ALL SELECT 2, 7) q WHERE held.id = q.id", "1:- 2:7 3:3 4:4"),
    ("UPDATE held SET n = q.n FROM (SELECT 1 AS id, CASE WHEN false THEN 1 END AS n) q WHERE held.id = q.id", "1:- 2:2 3:3 4:4"),
    ("MERGE INTO held USING (SELECT 1 AS id) q ON held.id = q.id WHEN MATCHED THEN UPDATE SET n = NULL", "1:- 2:2 3:3 4:4"),
    ("INSERT INTO held VALUES (1, 5) ON CONFLICT (id) DO UPDATE SET n = NULL", "1:- 2:2 3:3 4:4"),
];

#[test]
fn should_refuse_an_untyped_null_of_a_source_for_a_number_column() {
    // Arrange
    let expected = JOINED.map(|_| Some("42804".to_owned()));

    // Act
    let (codes, held) = refused(&JOINED, HELD);

    // Assert
    assert_eq!(codes, expected);
    assert_eq!(held, text_rows("1:1 2:2 3:3 4:4"));
}

#[test]
fn should_refuse_an_untyped_null_of_an_inserted_query_for_a_number_column() {
    // Arrange
    let expected = INSERTED.map(|_| Some("42804".to_owned()));

    // Act
    let (codes, held) = refused(&INSERTED, HELD);

    // Assert
    assert_eq!(codes, expected);
    assert_eq!(held, text_rows("1:1 2:2 3:3 4:4"));
}

#[test]
fn should_refuse_an_untyped_null_of_a_subquery_for_a_number_column() {
    // Arrange
    let expected = SUBQUERIES.map(|_| Some("42804".to_owned()));

    // Act
    let (codes, held) = refused(&SUBQUERIES, HELD);

    // Assert
    assert_eq!(codes, expected);
    assert_eq!(held, text_rows("1:1 2:2 3:3 4:4"));
}

#[test]
fn should_store_an_untyped_null_of_a_source_only_as_characters() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;
        for sql in [
            "CREATE TYPE mood AS ENUM ('sad', 'ok')",
            "CREATE TABLE mixed (id INT, b BOOLEAN, d DATE, j JSONB, a INT[], f DOUBLE PRECISION, m mood, t TEXT, v VARCHAR(5))",
            "INSERT INTO mixed (id, d, t, v) VALUES (1, '2024-01-02', 'x', 'y')",
        ] {
            session.rows(sql).await;
        }
        let mut expected = vec![Some("42804".to_owned()); TYPED.len()];
        expected.extend([None, None]);

        // Act
        let mut codes = Vec::new();
        for column in TYPED.into_iter().chain(["t", "v"]) {
            let sql = format!(
                "UPDATE mixed SET {column} = q.n FROM (SELECT 1 AS id, NULL AS n) q WHERE mixed.id = q.id"
            );
            codes.push(wire::error_code(&session.frames(&sql).await));
        }
        let held = session
            .rows("SELECT d, t IS NULL, v IS NULL FROM mixed")
            .await;

        // Assert
        assert_eq!(codes, expected);
        assert_eq!(held, text_rows("2024-01-02:t:t"));
    });
}

/// A control: the value is the `NULL` itself, or it has a type.
#[test]
fn should_store_a_null_that_the_column_gives_its_type() {
    // Arrange
    let cases = in_both_orders(&STORED);
    let shown = |value: Option<String>| Some(value.unwrap_or_else(|| "-".to_owned()));

    // Act
    let mut found = run(&cases, &[]);

    // Assert
    for value in found.iter_mut().flat_map(|(_, held)| held).flatten() {
        *value = shown(value.take());
    }
    assert_held(&cases, found);
}
