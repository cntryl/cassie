//! A name without a schema that two tables of one query level have means
//! neither of them (#2326). The answers are those of `PostgreSQL` 18.6.

use crate::schema_twin_sources::{assert_returned, in_both_orders, refused, run, HELD};
use crate::support_wire_sessions::text_rows;

/// `BOTH` stands for `public.src` and `app.src`, in either order.
const QUERIES: [&str; 21] = [
    "SELECT src.n FROM BOTH",
    "SELECT src.* FROM BOTH",
    "SELECT src FROM BOTH",
    "SELECT row_to_json(src) FROM BOTH",
    "SELECT 1 FROM BOTH WHERE src.id = 1",
    "SELECT count(*) FROM BOTH GROUP BY src.id",
    "SELECT 1 FROM BOTH HAVING max(src.id) > 0",
    "SELECT 1 FROM BOTH ORDER BY src.id",
    "SELECT DISTINCT ON (src.id) 1 FROM BOTH",
    "SELECT sum(1) OVER (PARTITION BY src.id) FROM BOTH",
    "SELECT 1 FROM app.src JOIN src ON src.id = 1",
    "SELECT src.n FROM src JOIN app.src USING (id)",
    "SELECT q.n FROM BOTH, LATERAL (SELECT src.n) q",
    "SELECT 1 FROM BOTH WHERE EXISTS (SELECT 1 FROM cap WHERE cap.id = src.id)",
    "WITH q AS (SELECT src.n FROM BOTH) SELECT * FROM q",
    "SELECT * FROM (SELECT src.n FROM BOTH) q",
    "SELECT 1 UNION SELECT src.n FROM BOTH",
    "SELECT \"Src\".n FROM \"Src\", app.\"Src\"",
    "SELECT seen.n FROM seen, app.seen",
    "INSERT INTO held SELECT src.id + 10, 1 FROM BOTH",
    "CREATE TABLE made AS SELECT src.n FROM BOTH",
];

const WRITES: [&str; 13] = [
    "UPDATE held SET n = src.n FROM BOTH WHERE held.id = app.src.id",
    "UPDATE held SET n = 0 FROM BOTH WHERE held.id = src.id",
    "UPDATE held SET n = 0 FROM BOTH WHERE held.id = app.src.id RETURNING src.n",
    "UPDATE held SET n = 0 FROM BOTH WHERE held.id = app.src.id RETURNING src.*",
    "UPDATE held SET n = 0 FROM BOTH WHERE held.id = app.src.id RETURNING src",
    "UPDATE held SET n = (SELECT max(cap.n) FROM cap WHERE cap.id = src.id) FROM BOTH WHERE held.id = app.src.id",
    "DELETE FROM held USING BOTH WHERE held.id = src.id",
    "MERGE INTO held USING app.src JOIN src ON app.src.id = public.src.id ON held.id = src.id WHEN MATCHED THEN DELETE",
    "MERGE INTO held USING app.src JOIN src ON app.src.id = public.src.id ON held.id = app.src.id WHEN MATCHED THEN UPDATE SET n = src.n",
    "UPDATE held SET n = app.held.n FROM app.held WHERE held.id = app.held.id",
    "UPDATE held SET n = 0 FROM app.held WHERE app.held.id = 1 RETURNING held.n",
    "UPDATE held SET n = 0 FROM app.held WHERE app.held.id = 1 RETURNING held",
    "DELETE FROM held USING app.held WHERE held.id = 1",
];

/// Each of `statements` with its tables `src` in both orders.
fn in_orders(statements: &[&'static str]) -> Vec<String> {
    let cases: Vec<_> = statements.iter().map(|sql| (*sql, "")).collect();
    let written = in_both_orders(&cases).into_iter();
    written.map(|(sql, _)| sql).collect()
}

fn assert_ambiguous(statements: &[String], codes: &[Option<String>]) {
    for (sql, code) in statements.iter().zip(codes) {
        assert_eq!(code.as_deref(), Some("42P09"), "{sql}");
    }
}

#[test]
fn should_refuse_a_name_that_two_tables_of_a_query_have() {
    // Arrange
    let statements = in_orders(&QUERIES);

    // Act
    let (codes, held) = refused(&statements, HELD);

    // Assert
    assert_ambiguous(&statements, &codes);
    assert_eq!(held, text_rows("1:1 2:2 3:3 4:4"));
}

#[test]
fn should_refuse_a_name_that_two_tables_of_a_write_have() {
    // Arrange
    let statements = in_orders(&WRITES);

    // Act
    let (codes, held) = refused(&statements, HELD);

    // Assert
    assert_ambiguous(&statements, &codes);
    assert_eq!(held, text_rows("1:1 2:2 3:3 4:4"));
}

/// A control: each of these names means one table or an output column.
#[test]
fn should_read_a_name_that_one_table_of_its_level_has() {
    // Arrange
    let cases = in_both_orders(&[
        ("SELECT app.src.n, public.src.n FROM BOTH WHERE app.src.id = 1 AND public.src.id = 2", "5:902"),
        ("SELECT app.src.* FROM BOTH WHERE app.src.id = 1 AND public.src.id = 2", "1:5"),
        ("SELECT count(*) AS src FROM BOTH ORDER BY src", "9"),
        ("SELECT app.src.n AS src FROM BOTH GROUP BY src ORDER BY src", "5 6 8"),
        ("SELECT DISTINCT ON (src) app.src.n AS src FROM BOTH ORDER BY src", "5 6 8"),
        ("SELECT src.n FROM app.src s, src WHERE s.id = 4 AND src.id = 1", "901"),
        ("SELECT 1 FROM app.src, src JOIN cap ON src.id = cap.id WHERE cap.id = 1 AND app.src.id = 1", "1"),
        ("SELECT count(*) FROM BOTH WHERE EXISTS (SELECT 1 FROM src WHERE src.id = app.src.id)", "6"),
        ("SELECT src.n FROM src, app.src AS x(id, src) WHERE src.id = 1 AND x.id = 1", "901"),
        ("SELECT x.src FROM src, app.src AS x(id, src) WHERE src.id = 1 AND x.id = 1", "5"),
        ("UPDATE held SET n = src.n FROM app.src, (SELECT * FROM src) q WHERE held.id = src.id AND q.id = 3 RETURNING held.id, held.n", "1:5 2:6 4:8"),
    ]);

    // Act
    let found = run(&cases, &[]);

    // Assert
    assert_returned(&cases, found);
}
