//! In the `RETURNING` of a write, the name of a source stands for its row, as
//! the name of the target does (#2272). The answers are those of `PostgreSQL`
//! 18.6.

use crate::schema_twin_sources::{assert_returned, in_both_orders, refused, run, HELD};
use crate::support_wire_sessions::{text_rows, with_wire_fixture};

/// Each case is a write and the rows it returns.
const TABLES: [(&str, &str); 13] = [
    ("UPDATE held SET n = 0 FROM cap WHERE held.id = cap.id AND cap.id = 1 RETURNING cap", "(1,7)"),
    ("DELETE FROM held USING cap WHERE held.id = cap.id AND cap.id < 3 RETURNING cap", "(1,7) (2,8)"),
    ("DELETE FROM held USING cap AS c WHERE held.id = c.id AND c.id = 1 RETURNING c, held, c.n", "(1,7):(1,1):7"),
    ("DELETE FROM held USING \"Src\" WHERE held.id = \"Src\".id RETURNING \"Src\"", "(1,31) (2,32)"),
    ("DELETE FROM held USING public.cap, cap AS c WHERE held.id = cap.id AND c.id = 1 AND cap.id = 3 RETURNING cap, c", "(3,9):(1,7)"),
    ("DELETE FROM held USING cap AS c(a, b) WHERE held.id = c.a AND c.a = 1 RETURNING row_to_json(c)->>'n', c", "7:(1,7)"),
    ("DELETE FROM held USING cap WHERE held.id = cap.id AND cap.id = 1 RETURNING (cap).n, cap::text, cap IS NOT NULL", "7:(1,7):t"),
    ("DELETE FROM held USING public.src WHERE held.id = src.id AND EXISTS (SELECT 1 FROM app.src WHERE app.src.id = public.src.id AND app.src.n = 5) RETURNING src", "(1,901)"),
    ("WITH d AS (DELETE FROM held USING cap WHERE held.id = cap.id AND cap.id = 1 RETURNING cap) SELECT cap FROM d", "(1,7)"),
    ("MERGE INTO held USING cap ON held.id = cap.id WHEN MATCHED AND cap.id = 1 THEN UPDATE SET n = 0 RETURNING cap, held", "(1,7):(1,0)"),
    ("MERGE INTO held USING cap AS c ON held.id = c.id + 4 WHEN NOT MATCHED THEN INSERT VALUES (c.id + 4, c.n) RETURNING c, held", "(1,7):(5,7) (2,8):(6,8) (3,9):(7,9)"),
    ("DELETE FROM held USING cap AS c(cap, n) WHERE held.id = c.cap AND c.cap = 1 RETURNING cap", "1"),
    ("DELETE FROM held USING (SELECT 1 AS id, 5 AS cap) q, cap WHERE held.id = q.id AND cap.id = 1 RETURNING cap", "5"),
];

const DERIVED: [(&str, &str); 9] = [
    ("DELETE FROM held USING (SELECT 1 AS id, 'x' AS t) q WHERE held.id = q.id RETURNING q", "(1,x)"),
    ("UPDATE held SET n = q.b FROM (VALUES (1, 5), (2, 6)) q(id, b) WHERE held.id = q.id RETURNING q", "(1,5) (2,6)"),
    ("WITH q AS (SELECT 1 AS id, 'x' AS t) DELETE FROM held USING q WHERE held.id = q.id RETURNING q", "(1,x)"),
    ("DELETE FROM held USING seen WHERE held.id = seen.id AND seen.id = 1 RETURNING seen", "(1,901)"),
    ("DELETE FROM held USING cap, LATERAL (SELECT cap.n + 1 AS m) q WHERE held.id = cap.id RETURNING q", "(10) (8) (9)"),
    ("DELETE FROM held USING generate_series(1, 2) AS g(i) WHERE held.id = g.i RETURNING g", "1 2"),
    ("DELETE FROM held USING generate_series(1, 2) AS g WHERE held.id = g RETURNING g", "1 2"),
    ("DELETE FROM held USING (SELECT 1 AS k) q LEFT JOIN cap ON q.k = cap.id WHERE held.id = q.k RETURNING q, cap", "(1):(1,7)"),
    ("MERGE INTO held USING (SELECT 1 AS id, 2 AS b) q ON held.id = q.id WHEN MATCHED THEN DELETE RETURNING q", "(1,2)"),
];

/// Writes whose joins do not find a row of each source, or whose source has no
/// row for the target.
const MISSED: [(&str, &str); 5] = [
    ("DELETE FROM held USING cap LEFT JOIN \"Src\" AS s ON s.id = cap.id WHERE held.id = cap.id RETURNING coalesce(s::text, 'none'), cap", "(1,31):(1,7) (2,32):(2,8) none:(3,9)"),
    ("DELETE FROM held USING cap RIGHT JOIN \"Src\" AS s ON s.id = cap.id + 1 WHERE held.id = s.id RETURNING coalesce(cap::text, 'none'), s", "(1,7):(2,32) none:(1,31)"),
    ("DELETE FROM held USING cap FULL JOIN \"Src\" AS s ON s.id = cap.id + 1 WHERE held.id = coalesce(cap.id, s.id + 3) RETURNING cap IS NULL, s IS NULL", "f:f f:t f:t t:f"),
    ("MERGE INTO held USING cap ON held.id = cap.id WHEN NOT MATCHED BY SOURCE THEN DELETE RETURNING cap IS NULL, held", "t:(4,4)"),
    ("MERGE INTO held USING cap ON held.id = cap.id WHEN MATCHED AND cap.id = 1 THEN DELETE WHEN NOT MATCHED BY SOURCE THEN DELETE RETURNING coalesce(cap::text, 'none')", "(1,7) none"),
];

#[test]
fn should_return_the_row_that_the_name_of_a_source_table_stands_for() {
    // Arrange
    let cases = in_both_orders(&TABLES);

    // Act
    let found = run(&cases, &[]);

    // Assert
    assert_returned(&cases, found);
}

#[test]
fn should_return_the_row_that_the_name_of_a_derived_source_stands_for() {
    // Arrange
    let cases = in_both_orders(&DERIVED);

    // Act
    let found = run(&cases, &[]);

    // Assert
    assert_returned(&cases, found);
}

#[test]
fn should_return_null_for_the_row_of_a_source_that_has_none() {
    // Arrange
    let cases = in_both_orders(&MISSED);

    // Act
    let found = run(&cases, &[]);

    // Assert
    assert_returned(&cases, found);
}

#[test]
fn should_return_the_columns_of_a_derived_source_without_a_row_identity() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;
        for sql in [
            "CREATE TABLE held (id INT, n INT)",
            "INSERT INTO held VALUES (1, 1)",
            "CREATE TABLE keyed (k INT, x INT)",
            "INSERT INTO keyed VALUES (1, 5)",
        ] {
            session.rows(sql).await;
        }

        // Act
        let found = session
            .rows("DELETE FROM held USING (SELECT * FROM keyed) q WHERE held.id = q.k RETURNING q")
            .await;

        // Assert
        assert_eq!(found, text_rows("(1,5)"));
    });
}

#[test]
fn should_return_the_row_of_a_source_in_a_prepared_write() {
    // Arrange
    let cases = in_both_orders(&[
        ("DELETE FROM held USING cap AS c WHERE held.id = c.id AND c.id = $1 RETURNING c", "(1,7)"),
        ("UPDATE held SET n = 0 FROM (SELECT $1::int AS id, 3 AS b) q WHERE held.id = q.id RETURNING q, held", "(1,3):(1,0)"),
    ]);

    // Act
    let found = run(&cases, &["1"]);

    // Assert
    assert_returned(&cases, found);
}

/// `PostgreSQL` returns `NULL` here. A derived row has nothing that tells a row
/// of `NULL`s from none, so it is refused as it is in a `SELECT`.
#[test]
fn should_refuse_the_row_of_a_derived_source_that_a_join_may_not_find() {
    // Arrange
    let writes = [
        "DELETE FROM held USING cap LEFT JOIN (SELECT 1 AS k) q ON q.k = cap.id WHERE held.id = cap.id RETURNING q",
        "MERGE INTO held USING (SELECT 1 AS k) q ON held.id = q.k WHEN NOT MATCHED BY SOURCE THEN DELETE RETURNING q",
    ];

    // Act
    let (codes, held) = refused(&writes, HELD);

    // Assert
    assert_eq!(codes, writes.map(|_| Some("0A000".to_owned())));
    assert_eq!(held, text_rows("1:1 2:2 3:3 4:4"));
}

/// A control: a name that no relation and no column has is still refused.
#[test]
fn should_refuse_a_returned_name_that_nothing_has() {
    // Arrange
    let writes = [
        "DELETE FROM held USING cap WHERE held.id = cap.id RETURNING nope",
        "DELETE FROM held USING cap AS c WHERE held.id = c.id RETURNING cap",
        "UPDATE held AS h SET n = 0 FROM cap WHERE h.id = cap.id RETURNING held",
    ];

    // Act
    let (codes, held) = refused(&writes, HELD);

    // Assert
    assert_eq!(codes, writes.map(|_| Some("42703".to_owned())));
    assert_eq!(held, text_rows("1:1 2:2 3:3 4:4"));
}
