//! The columns of a ranked search reach the client with their types (#2410).
//! An enum value closed the connection, an array was its storage document.
//! The expected values are PostgreSQL 18.6's for the same columns.

use crate::support_pgwire as wire;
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

/// Refs #2487.
#[test]
fn should_describe_a_prepared_snippet_as_text() {
    // Arrange
    let result = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for sql in SETUP {
            session.rows(sql).await;
        }
        session
            .exchange(vec![
                wire::parse_frame_with_types(
                    "ranked_snippet",
                    "SELECT n, snippet(body, $1) AS sn FROM t WHERE search(body, $1) \
                     ORDER BY search_score(body, $1) DESC LIMIT 1",
                    &[25],
                ),
                wire::describe_statement_frame("ranked_snippet"),
                wire::bind_frame("ranked_portal", "ranked_snippet", &["alpha"]),
                wire::describe_portal_frame("ranked_portal"),
                wire::execute_frame("ranked_portal"),
                wire::sync_frame(),
            ])
            .await
    });

    // Act
    let parameter_types = result
        .iter()
        .find(|(tag, _)| *tag == b't')
        .map(|(_, payload)| wire::parse_parameter_description(payload))
        .expect("ParameterDescription");
    let description = result
        .iter()
        .find(|(tag, _)| *tag == b'T')
        .map(|(_, payload)| wire::parse_row_description(payload))
        .expect("RowDescription");
    let rows = wire::data_rows(&result);

    // Assert
    assert_eq!(parameter_types, vec![25]);
    assert_eq!(
        description
            .iter()
            .map(|field| field.name.as_str())
            .collect::<Vec<_>>(),
        ["n", "sn"]
    );
    assert_eq!(
        description
            .iter()
            .map(|field| field.type_oid)
            .collect::<Vec<_>>(),
        [1700, 25]
    );
    assert_eq!(
        rows,
        vec![vec![
            Some("1.50".to_owned()),
            Some("<mark>alpha</mark>".to_owned())
        ]]
    );
}
