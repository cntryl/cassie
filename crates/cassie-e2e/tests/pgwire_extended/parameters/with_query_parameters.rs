//! Undeclared parameters beside the columns of a `WITH` query, and declared ones
//! in a query that a write reads.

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
            "WITH u AS (UPDATE source t SET v = 7 FROM note AS n \
             WHERE n.source_id = t.id AND n.body = $1 \
             RETURNING t.id, n.body) SELECT id || body FROM u",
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

/// A declared parameter type, a value and the column that stores an array of it.
const DECLARED: [(i32, &str, &str); 4] = [
    (23, "5", "ints"),
    (20, "5000000000", "bigs"),
    (701, "1.5", "floats"),
    (16, "t", "bools"),
];

/// Runs `write` once for each of `DECLARED` and returns the rows of the table.
fn held(write: &'static str) -> Vec<Rows> {
    with_wire_fixture(move |fixture| async move {
        let mut session = fixture.connect().await;
        session
            .rows(
                "CREATE TABLE w (n INT PRIMARY KEY, ints INT[], bigs BIGINT[], floats FLOAT[], \
                 bools BOOLEAN[])",
            )
            .await;
        let mut held = Vec::new();
        for (declared, value, column) in DECLARED {
            session.rows("DELETE FROM w").await;
            session.rows("INSERT INTO w (n) VALUES (1)").await;
            let write = write.replace("{c}", column);
            session.described_rows(&write, &[declared], &[value]).await;
            let read = format!("SELECT {column}::text FROM w ORDER BY n DESC LIMIT 1");
            held.push(session.rows(&read).await);
        }
        held
    })
}

#[test]
fn should_store_an_array_of_a_declared_parameter_from_a_with_query() {
    // Arrange
    let writes = [
        "WITH q AS (SELECT 1 AS k, ARRAY[$1] AS v) \
         UPDATE w SET {c} = q.v FROM q WHERE q.k = w.n",
        "WITH q AS (SELECT 1 AS k, ARRAY[$1] AS v), p AS (SELECT * FROM q) \
         UPDATE w SET {c} = p.v FROM p WHERE p.k = w.n",
        "WITH q AS (SELECT 1 AS k, ARRAY[$1] AS v) \
         UPDATE w SET {c} = coalesce(q.v, NULL) FROM q WHERE q.k = w.n",
        "WITH q AS (SELECT 1 AS k, ARRAY[$1, $1] AS v) \
         UPDATE w SET {c} = q.v[2:2] FROM q WHERE q.k = w.n",
        "WITH q AS (SELECT 1 AS k, ARRAY[$1] AS v) MERGE INTO w USING q ON q.k = w.n \
         WHEN MATCHED THEN UPDATE SET {c} = q.v",
        "WITH q AS (SELECT 2 AS k, ARRAY[$1] AS v) MERGE INTO w USING q ON q.k = w.n \
         WHEN NOT MATCHED THEN INSERT (n, {c}) VALUES (q.k, q.v)",
    ];

    // Act
    let actual = writes.map(|write| (write, held(write)));

    // Assert
    let stored = || DECLARED.map(|(_, value, _)| row(&format!("{{{value}}}")));
    assert_eq!(actual, writes.map(|write| (write, stored().to_vec())));
}

#[test]
fn should_store_an_array_that_a_write_builds_of_a_selected_parameter() {
    // Arrange
    let writes = [
        "WITH q AS (SELECT 1 AS k, $1 AS v) MERGE INTO w USING q ON q.k = w.n \
         WHEN MATCHED THEN UPDATE SET {c} = ARRAY[q.v]",
        "MERGE INTO w USING (SELECT 1 AS k, $1 AS v) q ON q.k = w.n \
         WHEN MATCHED THEN UPDATE SET {c} = ARRAY[q.v]",
        "WITH q AS (SELECT 1 AS k, $1 AS v) \
         UPDATE w SET {c} = ARRAY[q.v] FROM q WHERE q.k = w.n",
        "UPDATE w SET {c} = ARRAY[q.v] FROM (SELECT 1 AS k, $1 AS v) q WHERE q.k = w.n",
    ];

    // Act
    let actual = writes.map(|write| (write, held(write)));

    // Assert
    let stored = || DECLARED.map(|(_, value, _)| row(&format!("{{{value}}}")));
    assert_eq!(actual, writes.map(|write| (write, stored().to_vec())));
}

#[test]
fn should_delete_by_an_array_of_a_declared_parameter_from_a_with_query() {
    // Arrange
    let conditions = ["q.v = ARRAY[1]", "q.v[1] = w.n"];

    // Act
    let left = conditions.map(|condition| {
        with_wire_fixture(move |fixture| async move {
            let mut session = fixture.connect().await;
            session.rows("CREATE TABLE w (n INT PRIMARY KEY)").await;
            session.rows("INSERT INTO w VALUES (1)").await;
            let delete = format!(
                "WITH q AS (SELECT ARRAY[$1] AS v) DELETE FROM w USING q WHERE {condition}"
            );
            session.described_rows(&delete, &[23], &["1"]).await;
            (condition, session.rows("SELECT n FROM w").await)
        })
    });

    // Assert
    assert_eq!(left, conditions.map(|condition| (condition, Rows::new())));
}

/// A declared parameter type, a value and its text in an array.
const TEXTS: [(i32, &str, &str); 7] = [
    (23, "5", "{5}"),
    (20, "5000000000", "{5000000000}"),
    (16, "t", "{true}"),
    (701, "1.5", "{1.5}"),
    (3802, "[1]", "{[1]}"),
    (1114, "2026-01-02 03:04:05", "{\"2026-01-02 03:04:05\"}"),
    (25, "a b", "{\"a b\"}"),
];

#[test]
fn should_store_the_text_of_a_selected_parameter_in_a_text_array() {
    // Arrange
    let writes = [
        (
            "UPDATE w SET ta = ARRAY[q.v] FROM (SELECT 1 AS k, $1 AS v) q WHERE q.k = w.n",
            "ta",
        ),
        (
            "WITH q AS (SELECT 1 AS k, $1 AS v) \
             UPDATE w SET va = ARRAY[q.v] FROM q WHERE q.k = w.n",
            "va",
        ),
        (
            "UPDATE w SET ta = ARRAY[q.v]::text[] FROM (SELECT 1 AS k, $1 AS v) q \
             WHERE q.k = w.n",
            "ta",
        ),
        (
            "MERGE INTO w USING (SELECT 1 AS k, $1 AS v) q ON q.k = w.n \
             WHEN MATCHED THEN UPDATE SET ta = ARRAY[q.v]",
            "ta",
        ),
        (
            "WITH q AS (SELECT 2 AS k, $1 AS v) MERGE INTO w USING q ON q.k = w.n \
             WHEN NOT MATCHED THEN INSERT (n, va) VALUES (q.k, ARRAY[q.v])",
            "va",
        ),
        (
            "UPDATE w SET ta = CASE WHEN q.k = 1 THEN ARRAY[q.v] END \
             FROM (SELECT 1 AS k, $1 AS v) q WHERE q.k = w.n",
            "ta",
        ),
        (
            "UPDATE w SET ta = (SELECT ARRAY[q.v]) FROM (SELECT 1 AS k, $1 AS v) q \
             WHERE q.k = w.n",
            "ta",
        ),
        (
            "UPDATE w SET ta = ARRAY[(SELECT q.v)] FROM (SELECT 1 AS k, $1 AS v) q \
             WHERE q.k = w.n",
            "ta",
        ),
    ];

    // Act
    let actual = writes.map(|(write, column)| {
        with_wire_fixture(move |fixture| async move {
            let mut session = fixture.connect().await;
            session
                .rows("CREATE TABLE w (n INT PRIMARY KEY, ta TEXT[], va VARCHAR(40)[])")
                .await;
            let mut held = Vec::new();
            for (declared, value, _) in TEXTS {
                session.rows("DELETE FROM w").await;
                session.rows("INSERT INTO w (n) VALUES (1)").await;
                session.described_rows(write, &[declared], &[value]).await;
                let read = format!("SELECT {column}::text FROM w ORDER BY n DESC LIMIT 1");
                held.push(session.rows(&read).await);
            }
            (write, held)
        })
    });

    // Assert
    let stored = || TEXTS.map(|(_, _, text)| row(text)).to_vec();
    assert_eq!(actual, writes.map(|(write, _)| (write, stored())));
}

#[test]
fn should_return_the_text_of_a_selected_timestamp_parameter() {
    // Arrange
    let updates = [
        "UPDATE w SET n = 1 FROM (SELECT $1 AS v) q RETURNING ARRAY[q.v]::text",
        "WITH q AS (SELECT $1 AS v) UPDATE w SET n = 1 FROM q RETURNING ARRAY[q.v]::text",
    ];

    // Act
    let actual = updates.map(|update| {
        with_wire_fixture(move |fixture| async move {
            let mut session = fixture.connect().await;
            session.rows("CREATE TABLE w (n INT PRIMARY KEY)").await;
            session.rows("INSERT INTO w VALUES (1)").await;
            let (_, rows) = session
                .described_rows(update, &[1114], &["2026-01-02 03:04:05"])
                .await;
            (update, rows)
        })
    });

    // Assert
    let expected = row("{\"2026-01-02 03:04:05\"}");
    assert_eq!(actual, updates.map(|update| (update, expected.clone())));
}

#[test]
fn should_keep_the_fraction_of_a_selected_parameter_beside_an_integer() {
    // Arrange
    let merge = "MERGE INTO w USING (SELECT 1 AS k, $1 AS v) q ON q.k = w.n \
                 WHEN MATCHED THEN UPDATE SET";
    let source = "FROM (SELECT 1 AS k, $1 AS v) q WHERE q.k = w.n";
    let writes = [
        (format!("{merge} na = ARRAY[q.v, 1]"), "{2.50,1.00}"),
        (
            format!("{merge} na = ARRAY[coalesce(q.v, 1), 1]"),
            "{2.50,1.00}",
        ),
        (
            format!("{merge} na = ARRAY[ARRAY[q.v], ARRAY[1]]"),
            "{{2.50},{1.00}}",
        ),
        (
            format!("UPDATE w SET (na, n) = (SELECT ARRAY[q.v, 1], 1) {source}"),
            "{2.50,1.00}",
        ),
        (
            format!("UPDATE w SET ta = ARRAY[q.v, 1] {source}"),
            "{2.50,1}",
        ),
    ];
    let expected = writes.clone().map(|(write, stored)| (write, row(stored)));

    // Act
    let actual = writes.map(|(write, _)| {
        with_wire_fixture(move |fixture| async move {
            let mut session = fixture.connect().await;
            session
                .rows("CREATE TABLE w (n INT PRIMARY KEY, na NUMERIC(8,2)[], ta TEXT[])")
                .await;
            session.rows("INSERT INTO w (n) VALUES (1)").await;
            session.described_rows(&write, &[1700], &["2.50"]).await;
            let stored = session
                .rows("SELECT coalesce(na::text, ta::text) FROM w")
                .await;
            (write, stored)
        })
    });

    // Assert
    assert_eq!(actual, expected);
}
