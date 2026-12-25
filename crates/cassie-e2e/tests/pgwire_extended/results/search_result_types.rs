//! The columns of a ranked search reach the client with their types (#2410).
//! An enum value closed the connection, an array was its storage document.
//! The expected values are PostgreSQL 18.6's for the same columns.

use crate::support_wire_sessions::{text_rows, with_wire_fixture};

const SETUP: [&str; 6] = [
    "CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')",
    "CREATE TYPE pair AS (a INT, b NUMERIC)",
    "CREATE TABLE t (body TEXT, n NUMERIC(8,2), d DATE, m mood, a INT[], c CHAR(3)[], j JSONB, p pair)",
    "INSERT INTO t VALUES ('alpha', 1.5, '2026-01-02', 'happy', '{1,2}', '{abc}', '\"x\"', '(1,2.5)')",
    "INSERT INTO t VALUES ('gamma', 1.5, '2026-01-02', 'happy', '{1,2}', '{abc}', '\"x\"', '(1,2.5)')",
    "CREATE INDEX t_body ON t USING fulltext (body)",
];

#[test]
fn should_send_the_columns_of_a_ranked_search_with_their_types() {
    // Arrange
    let read = "SELECT n, d, m, a, c, j, p, search_score(body, 'alpha') AS s \
         FROM t WHERE search(body, 'alpha')";
    let expected = text_rows("1.50:2026-01-02:happy:{1,2}:{abc}:\"x\":(1,2.5)");

    // Act
    let found = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for sql in SETUP {
            session.rows(sql).await;
        }
        let mut found = Vec::new();
        for tail in ["", " AND m > 'sad' ORDER BY s DESC LIMIT 5"] {
            let mut rows = session.rows(&format!("{read}{tail}")).await;
            for row in &mut rows {
                row.pop();
            }
            found.push(rows);
        }
        found
    });

    // Assert
    assert_eq!(found, [expected.clone(), expected]);
}
