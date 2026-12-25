//! The old and the new row of `RETURNING` reach the client with the types of
//! their columns (#2440). An enum value closed the connection, an array was
//! its storage document. The expected values are PostgreSQL 18.6's.

use crate::support_wire_sessions::{text_rows, with_wire_fixture};

const SETUP: [&str; 5] = [
    "CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')",
    "CREATE TABLE t (id INT PRIMARY KEY, n NUMERIC(8,2), m mood, a NUMERIC[], i INT[], d DATE)",
    "CREATE TABLE s (id INT)",
    "INSERT INTO t VALUES (1, 1.5, 'happy', '{1.5,2}', '{1}', '2026-01-02')",
    "INSERT INTO s VALUES (1)",
];

const RETURNING: &str =
    "RETURNING WITH (OLD AS o, NEW AS w) o.n, w.n, o.m, w.m, o.a, w.a, o.i, w.i, o.d, w.d";

const STATEMENTS: [(&str, &str); 5] = [
    (
        "INSERT INTO t VALUES (1, 3, 'sad', '{2}', '{4,5}', '2026-01-03') ON CONFLICT (id) DO UPDATE \
         SET n = excluded.n, m = excluded.m, a = excluded.a, i = excluded.i, d = excluded.d",
        "1.50:3.00:happy:sad:{1.5,2}:{2}:{1}:{4,5}:2026-01-02:2026-01-03",
    ),
    (
        "UPDATE t SET n = n * 2, m = 'ok', a = a || 0.5, i = i || 6, d = d + 1",
        "3.00:6.00:sad:ok:{2}:{2,0.5}:{4,5}:{4,5,6}:2026-01-03:2026-01-04",
    ),
    (
        "UPDATE t SET m = 'happy' FROM s WHERE s.id = t.id",
        "6.00:6.00:ok:happy:{2,0.5}:{2,0.5}:{4,5,6}:{4,5,6}:2026-01-04:2026-01-04",
    ),
    (
        "MERGE INTO t USING s ON t.id = s.id WHEN MATCHED THEN UPDATE SET m = 'sad', i = '{9}'",
        "6.00:6.00:happy:sad:{2,0.5}:{2,0.5}:{4,5,6}:{9}:2026-01-04:2026-01-04",
    ),
    (
        "UPDATE t SET n = 1, a = '{}'",
        "6.00:1.00:sad:sad:{2,0.5}:{}:{9}:{9}:2026-01-04:2026-01-04",
    ),
];

#[test]
fn should_send_row_images_with_the_types_of_their_columns() {
    // Arrange
    let expected = STATEMENTS.map(|(_, row)| text_rows(row));

    // Act
    let (returned, deleted) = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for sql in SETUP {
            session.rows(sql).await;
        }
        let mut returned = Vec::new();
        for (sql, _) in STATEMENTS {
            returned.push(session.rows(&format!("{sql} {RETURNING}")).await);
        }
        let deleted = "DELETE FROM t RETURNING WITH (OLD AS o, NEW AS w) \
             o.m, o.a, o.i, o.d, w.m IS NULL, w.a IS NULL";
        (returned, session.rows(deleted).await)
    });

    // Assert
    assert_eq!(returned, expected);
    assert_eq!(deleted, text_rows("sad:{}:{9}:2026-01-04:t:t"));
}
