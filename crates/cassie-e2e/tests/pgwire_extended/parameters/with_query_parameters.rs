//! Undeclared parameters beside the columns of a `WITH` query.

use crate::support_wire_sessions::{with_wire_fixture, Rows};

fn run(setup: &'static [&'static str], sql: &'static str, parameters: &'static [&str]) -> Rows {
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session
            .rows("CREATE TABLE source (id INT PRIMARY KEY, v INT)")
            .await;
        session
            .rows("INSERT INTO source VALUES (1, 100), (3, 300)")
            .await;
        for statement in setup {
            session.rows(statement).await;
        }
        session.extended_rows(sql, parameters).await
    })
}

fn row(value: &str) -> Rows {
    vec![vec![Some(value.to_owned())]]
}

#[test]
fn should_type_a_parameter_by_the_column_of_a_with_query() {
    // Arrange
    let statements = [
        "WITH s AS (SELECT id, v FROM source) SELECT v FROM s WHERE id = $1",
        "WITH s AS (SELECT id, v FROM source) SELECT s.v FROM s WHERE s.id = $1",
        "WITH s AS (SELECT id, v FROM source) SELECT x.v FROM s x WHERE x.id = $1",
        "WITH s(k, w) AS (SELECT id, v FROM source) SELECT w FROM s WHERE k = $1",
        "WITH s AS (SELECT * FROM source) SELECT v FROM s WHERE id = $1",
        "WITH s AS (SELECT id, v FROM source) \
         SELECT s.v FROM source t JOIN s ON s.id = t.id WHERE s.id = $1",
        "WITH RECURSIVE s(id, v) AS (SELECT id, v FROM source \
         UNION SELECT id, v FROM s) SELECT v FROM s WHERE id = $1",
        "WITH \"S\" AS (SELECT id, v FROM source) SELECT v FROM \"S\" WHERE \"S\".id = $1",
    ];

    // Act
    let actual = statements.map(|sql| (sql, run(&[], sql, &["3"])));

    // Assert
    assert_eq!(actual, statements.map(|sql| (sql, row("300"))));
}

#[test]
fn should_type_a_parameter_in_a_query_nested_below_the_with_query() {
    // Arrange
    let statements = [
        "WITH s AS (SELECT id, v FROM source), t AS (SELECT v FROM s WHERE id = $1) \
         SELECT v FROM t",
        "WITH s AS (SELECT id, v FROM source) \
         SELECT v FROM source WHERE id IN (SELECT id FROM s WHERE id = $1)",
        "WITH s AS (SELECT id, v FROM source) \
         SELECT v FROM (SELECT v FROM s WHERE id = $1) d",
        "WITH s AS (SELECT id, v FROM source) \
         SELECT v FROM source WHERE id < 0 UNION ALL SELECT v FROM s WHERE id = $1",
    ];

    // Act
    let actual = statements.map(|sql| (sql, run(&[], sql, &["3"])));

    // Assert
    assert_eq!(actual, statements.map(|sql| (sql, row("300"))));
}

#[test]
fn should_type_a_parameter_in_a_write_that_reads_a_with_query() {
    // Arrange
    let statements = [
        (
            "WITH s AS (SELECT id, v FROM source) INSERT INTO source \
             SELECT id + 10, v FROM s WHERE id = $1 RETURNING v",
            "300",
        ),
        (
            "WITH s AS (SELECT id, v FROM source) UPDATE source SET v = 7 \
             WHERE id IN (SELECT id FROM s WHERE id = $1) RETURNING v",
            "7",
        ),
        (
            "WITH s AS (SELECT id, v FROM source) DELETE FROM source \
             WHERE id IN (SELECT id FROM s WHERE id = $1) RETURNING v",
            "300",
        ),
    ];

    // Act
    let actual = statements.map(|(sql, _)| (sql, run(&[], sql, &["3"])));

    // Assert
    assert_eq!(actual, statements.map(|(sql, value)| (sql, row(value))));
}

#[test]
fn should_type_a_parameter_by_the_with_query_that_hides_a_table() {
    // Arrange
    let setup = &[
        "CREATE TABLE s (id TIMESTAMP PRIMARY KEY, v INT)",
        "INSERT INTO s VALUES ('2026-01-01 00:00:00', 1)",
    ];
    let hidden = "WITH s AS (SELECT id, v FROM source) SELECT v FROM s WHERE id = $1";
    let qualified = "WITH s AS (SELECT id, v FROM source) SELECT v FROM public.s WHERE id = $1";

    // Act
    let actual = (
        run(setup, hidden, &["3"]),
        run(setup, qualified, &["2026-01-01 00:00:00"]),
    );

    // Assert
    assert_eq!(actual, (row("300"), row("1")));
}

#[test]
fn should_type_a_parameter_inside_a_data_modifying_with_query() {
    // Arrange
    let statements: [(&'static str, &'static [&'static str], &'static str); 7] = [
        (
            "WITH i AS (INSERT INTO source SELECT id + 10, v FROM source WHERE id = $1 \
             RETURNING v) SELECT v FROM i",
            &["3"],
            "300",
        ),
        (
            "WITH i AS (INSERT INTO source VALUES ($1, $2) RETURNING v) SELECT v FROM i",
            &["9", "900"],
            "900",
        ),
        (
            "WITH u AS (UPDATE source SET v = $1 WHERE id = $2 RETURNING v) SELECT v FROM u",
            &["7", "3"],
            "7",
        ),
        (
            "WITH d AS (DELETE FROM source WHERE id = $1 RETURNING v) SELECT v FROM d",
            &["3"],
            "300",
        ),
        (
            "WITH s AS (SELECT id, v FROM source), \
             i AS (INSERT INTO source SELECT id + 10, v FROM s WHERE id = $1 RETURNING v) \
             SELECT v FROM i",
            &["3"],
            "300",
        ),
        (
            "WITH d AS (DELETE FROM source RETURNING id, v) SELECT v FROM d WHERE id = $1",
            &["3"],
            "300",
        ),
        (
            "WITH d AS (DELETE FROM source WHERE id = $1 RETURNING id, v) \
             INSERT INTO source SELECT id + 10, v FROM d RETURNING v",
            &["3"],
            "300",
        ),
    ];

    // Act
    let actual = statements.map(|(sql, parameters, _)| (sql, run(&[], sql, parameters)));

    // Assert
    assert_eq!(actual, statements.map(|(sql, _, value)| (sql, row(value))));
}

#[test]
fn should_type_a_parameter_by_a_column_of_the_source_of_a_write() {
    // Arrange
    let setup = &[
        "CREATE TABLE note (id TEXT PRIMARY KEY, source_id INT, body TEXT)",
        "INSERT INTO note VALUES ('n1', 1, 'a'), ('n3', 3, 'b')",
    ];
    let statements: [(&'static str, &'static [&'static str], &'static str); 6] = [
        (
            "UPDATE source SET v = 7 FROM note \
             WHERE note.source_id = source.id AND note.body = $1 RETURNING v",
            &["b"],
            "7",
        ),
        (
            "UPDATE source SET v = $1 FROM note n \
             WHERE n.source_id = source.id AND n.id = $2 RETURNING v",
            &["8", "n3"],
            "8",
        ),
        (
            "DELETE FROM source USING note \
             WHERE note.source_id = source.id AND body = $1 RETURNING v",
            &["b"],
            "300",
        ),
        (
            "WITH s AS (SELECT source_id, body FROM note) DELETE FROM source USING s \
             WHERE s.source_id = source.id AND s.body = $1 RETURNING v",
            &["b"],
            "300",
        ),
        (
            "WITH s AS (SELECT source_id, body FROM note), \
             u AS (UPDATE source SET v = 9 FROM s \
             WHERE s.source_id = source.id AND s.body = $1 RETURNING v) SELECT v FROM u",
            &["b"],
            "9",
        ),
        (
            "UPDATE source SET v = 6 FROM note JOIN source o ON o.id = note.source_id \
             WHERE o.id = source.id AND note.id = $1 AND source.id = $2 RETURNING source.v",
            &["n3", "3"],
            "6",
        ),
    ];

    // Act
    let actual = statements.map(|(sql, parameters, _)| (sql, run(setup, sql, parameters)));

    // Assert
    assert_eq!(actual, statements.map(|(sql, _, value)| (sql, row(value))));
}

#[test]
fn should_describe_the_qualified_columns_a_joined_with_write_returns() {
    // Arrange
    let setup = &[
        "CREATE TABLE note (id TEXT PRIMARY KEY, source_id INT, body TEXT)",
        "INSERT INTO note VALUES ('n1', 1, 'a'), ('n3', 3, 'b')",
    ];
    let statements = [
        (
            "WITH u AS (UPDATE source SET v = 7 FROM note \
             WHERE note.source_id = source.id AND note.body = $1 \
             RETURNING source.id, note.body) SELECT id || body FROM u",
            "3b",
        ),
        (
            "WITH u AS (UPDATE source t SET v = 7 FROM note AS \"N\" \
             WHERE \"N\".source_id = t.id AND \"N\".body = $1 \
             RETURNING t.id, \"N\".body) SELECT id || body FROM u",
            "3b",
        ),
        (
            "WITH d AS (DELETE FROM source USING note n JOIN source o ON o.id = n.source_id \
             WHERE o.id = source.id AND n.body = $1 \
             RETURNING source.v, o.id) SELECT v + id FROM d",
            "303",
        ),
        (
            "WITH s AS (SELECT source_id, body FROM note), \
             d AS (DELETE FROM source USING s WHERE s.source_id = source.id AND s.body = $1 \
             RETURNING source.id, s.body) SELECT id || body FROM d",
            "3b",
        ),
    ];

    // Act
    let actual = statements.map(|(sql, _)| (sql, run(setup, sql, &["b"])));

    // Assert
    assert_eq!(actual, statements.map(|(sql, value)| (sql, row(value))));
}
