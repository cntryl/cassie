//! Open issues about search: each test shows the right answers.

use crate::support_pgwire as wire;
use crate::support_sql_script::{sql, Database};
use crate::support_wire_sessions::with_wire_fixture;

/// Refs #2183.
#[test]
fn should_return_a_row_without_a_vector_from_hybrid_search() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE EXTENSION IF NOT EXISTS vector",
        "CREATE TABLE d (id INT PRIMARY KEY, body TEXT, e VECTOR(2))",
        "INSERT INTO d VALUES (1, 'red fox', '[1,0]'), (2, 'red red', NULL), (3, 'blue', \
         '[1,0]'), (4, 'red', '[0,1]')",
        "CREATE INDEX d_b ON d USING fulltext (body)",
    ]);
    let script = [
        sql(
            "SELECT id FROM (SELECT id, hybrid_score(search_score(body, 'red'), \
             vector_score(e, '[1,0]')) AS s FROM d WHERE search(body, 'red') ORDER BY s DESC \
             LIMIT 10) x ORDER BY id",
        )
        .returns(&["1", "2", "4"]),
        sql(
            "SELECT id FROM (SELECT id, hybrid_score(search_score(body, 'red'), \
             vector_score(e, '[1,0]')) AS s FROM d WHERE search(body, 'red') ORDER BY s DESC) \
             x ORDER BY id",
        )
        .returns(&["1", "2", "4"]),
        sql(
            "SELECT count(hybrid_score(search_score(body, 'red'), vector_score(e, '[1,0]'))) \
             >= 3 FROM d",
        )
        .returns(&["t"]),
        sql(
            "SELECT count(*) FROM (SELECT _id, hybrid_score(search_score(body, 'red'), \
             vector_score(e, '[1,0]')) AS s FROM d WHERE search(body, 'red') ORDER BY s DESC \
             LIMIT 10) x",
        )
        .returns(&["3"]),
        sql(
            "SELECT hybrid_score(search_score(body, 'red'), vector_score(e, '[1,0]')) = \
             hybrid_score(search_score(body, 'red'), 0) FROM d WHERE id = 2",
        )
        .returns(&["t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2188.
#[test]
fn should_use_the_index_settings_for_a_search_on_an_outer_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE docs (id INT PRIMARY KEY, body TEXT)",
        "INSERT INTO docs VALUES (1, 'running shoes'), (2, 'apple')",
        "CREATE INDEX docs_body ON docs USING fulltext (body) WITH (stemming = 'english')",
        "CREATE TABLE picks (id INT PRIMARY KEY, word TEXT)",
        "INSERT INTO picks VALUES (1, 'run'), (2, 'run')",
    ]);
    let script = [
        sql(
            "SELECT id FROM docs WHERE EXISTS (SELECT 1 FROM picks p WHERE p.id = docs.id AND \
             search(docs.body, p.word))",
        )
        .returns(&["1"]),
        sql(
            "SELECT d.id FROM docs d WHERE EXISTS (SELECT 1 FROM picks p WHERE p.id = d.id AND \
             search(d.body, p.word))",
        )
        .returns(&["1"]),
        sql(
            "SELECT d.id FROM docs d WHERE EXISTS (SELECT 1 FROM picks p WHERE p.id = d.id AND \
             search_score(d.body, p.word) > 0)",
        )
        .returns(&["1"]),
        sql(
            r#"SELECT "D".id FROM docs "D" WHERE EXISTS (SELECT 1 FROM picks p WHERE p.id = "D".id
             AND search("D".body, p.word))"#,
        )
        .returns(&["1"]),
        sql(
            "SELECT d.id FROM docs d WHERE EXISTS (SELECT 1 FROM picks p WHERE p.id = d.id AND \
             EXISTS (SELECT 1 WHERE search(d.body, p.word)))",
        )
        .returns(&["1"]),
        sql(
            "SELECT id FROM docs WHERE EXISTS (SELECT 1 FROM picks p WHERE p.id = docs.id AND \
             EXISTS (SELECT 1 WHERE search(docs.body, p.word)))",
        )
        .returns(&["1"]),
        sql(
            "UPDATE docs SET body = body WHERE EXISTS (SELECT 1 FROM picks p WHERE p.id = docs.id \
             AND search(docs.body, p.word))",
        )
        .completes("UPDATE 1"),
        sql(
            "DELETE FROM docs WHERE EXISTS (SELECT 1 FROM picks p WHERE p.id = docs.id AND \
             search(docs.body, p.word)) RETURNING id",
        )
        .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2214.
#[test]
fn should_score_a_joined_derived_table_in_a_write_as_in_a_select() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, s DOUBLE PRECISION)",
        "CREATE TABLE docs (id INT PRIMARY KEY, kind INT, body TEXT)",
        "INSERT INTO docs VALUES (1, 1, 'word'), (2, 1, 'word other thing'), (3, 2, 'nothing \
         here at all'), (4, 2, 'more text without it'), (5, 2, 'word')",
        "INSERT INTO t (id) VALUES (1), (2)",
        "CREATE INDEX docs_b ON docs USING fulltext (body)",
    ]);
    let script = [
        sql(
            "UPDATE t SET s = search_score(d.body, 'word') FROM (SELECT * FROM docs WHERE kind \
             = 1) d WHERE d.id = t.id",
        )
        .completes("UPDATE 2"),
        sql(
            "SELECT t.id, t.s = search_score(d.body, 'word') FROM t JOIN (SELECT * FROM docs \
             WHERE kind = 1) d ON d.id = t.id ORDER BY t.id",
        )
        .returns(&["1|t", "2|t"]),
        sql(
            "WITH d AS (SELECT * FROM docs WHERE kind = 1) UPDATE t SET s = \
             search_score(d.body, 'word') FROM d WHERE d.id = t.id",
        )
        .completes("UPDATE 2"),
        sql(
            "WITH d AS (SELECT * FROM docs WHERE kind = 1) SELECT t.id, t.s = \
             search_score(d.body, 'word') FROM t JOIN d ON d.id = t.id ORDER BY t.id",
        )
        .returns(&["1|t", "2|t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2214.
#[test]
fn should_score_a_derived_write_without_running_its_volatile_projection_twice() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SEQUENCE seen",
        "CREATE TABLE t (id INT PRIMARY KEY, s DOUBLE PRECISION)",
        "CREATE TABLE docs (id INT PRIMARY KEY, body TEXT)",
        "INSERT INTO t (id) VALUES (1)",
        "INSERT INTO docs VALUES (1, 'word'), (2, 'other')",
        "CREATE INDEX docs_b ON docs USING fulltext (body)",
    ]);
    let script = [
        sql(
            "UPDATE t SET s = search_score(d.body, 'word') FROM (SELECT id, body, \
             nextval('seen') AS n FROM docs WHERE id = 1) d WHERE d.id = t.id AND d.n = 1",
        )
        .completes("UPDATE 1"),
        sql("SELECT currval('seen')").returns(&["1"]),
        sql(
            "SELECT t.s = search_score(d.body, 'word') FROM t JOIN (SELECT id, body FROM docs \
             WHERE id = 1) d ON d.id = t.id",
        )
        .returns(&["t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2356.
#[test]
fn should_use_the_index_settings_for_a_search_through_a_view_of_a_join() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE docs (id INT PRIMARY KEY, body TEXT, n INT)",
        "CREATE TABLE auth (id INT PRIMARY KEY, name TEXT)",
        "INSERT INTO docs VALUES (1, 'the running dogs', 1)",
        "INSERT INTO auth VALUES (1, 'x')",
        "CREATE INDEX docs_ft ON docs USING fulltext (body) WITH (analyzer = standard, \
         stop_words = none, accent_folding = true)",
        "CREATE VIEW v1 AS SELECT docs.id, docs.body, auth.name FROM docs JOIN auth ON auth.id \
         = docs.n",
        "CREATE VIEW v2 AS SELECT docs.id, docs.body AS content, auth.name FROM docs JOIN auth \
         ON auth.id = docs.n",
    ]);
    let script = [
        sql("SELECT id FROM docs WHERE search(body, 'the')").returns(&["1"]),
        sql("SELECT id FROM v1 WHERE search(body, 'the')").returns(&["1"]),
        sql(
            "SELECT id, search_score(body, 'the') > 0, snippet(body, 'the') FROM v1 \
             WHERE search(body, 'the')",
        )
        .returns(&["1|t|<mark>the</mark> running dogs"]),
        sql(
            "SELECT id, search_score(content, 'the') > 0, snippet(content, 'the') FROM v2 \
             WHERE search(content, 'the')",
        )
        .returns(&["1|t|<mark>the</mark> running dogs"]),
        sql("SELECT id FROM (SELECT body AS content, id FROM docs) d WHERE search(content, 'the')")
            .returns(&["1"]),
        sql(
            "WITH notes AS (SELECT body AS content, id FROM docs) SELECT id FROM notes \
             WHERE search(content, 'the')",
        )
        .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2487.
#[test]
fn should_return_a_snippet_under_its_own_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE EXTENSION IF NOT EXISTS vector",
        "CREATE TABLE d (k INT PRIMARY KEY, g INT, n INT, body TEXT, v VECTOR(2))",
        "INSERT INTO d VALUES (1, 7, 5, 'a fox', '[1,0]'), (2, 7, 6, 'fox fox', NULL), (3, 8, \
         7, 'dog', '[0,1]')",
        "CREATE INDEX d_b ON d USING fulltext (body)",
    ]);
    let statement = sql(
        "SELECT snippet(body, 'fox') AS sn, k, search_score(body, 'fox') AS s FROM d WHERE \
         search(body, 'fox') ORDER BY s DESC LIMIT 5",
    )
    .names(&["sn", "k", "s"])
    .types(&[25, 23, 701])
    .returns(&[
        "<mark>fox</mark> <mark>fox</mark>|2|0.5665797174469142",
        "a <mark>fox</mark>|1|0.5235483465015789",
    ]);
    let script = [
        statement,
        sql(
            "SELECT k, snippet(body, 'fox') AS sn, n, snippet(body, 'fox') AS sn2, \
             search_score(body, 'fox') AS s FROM d WHERE search(body, 'fox') AND n = 5 \
             ORDER BY s DESC LIMIT 1",
        )
        .names(&["k", "sn", "n", "sn2", "s"])
        .types(&[23, 25, 23, 25, 701])
        .returns(&["1|a <mark>fox</mark>|5|a <mark>fox</mark>|0.5235483465015789"]),
        sql(
            "SELECT snippet(body, 'fox') AS sn, k, search_score(body, 'fox') AS s FROM d \
             WHERE search(body, 'fox') AND k = 1",
        )
        .returns(&["a <mark>fox</mark>|1|0.5235483465015789"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2487.
#[test]
fn should_return_snippets_beside_star_across_derived_write_sources() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE EXTENSION IF NOT EXISTS vector",
        "CREATE TABLE plain_docs (k INT PRIMARY KEY, n INT, body TEXT, v VECTOR(2))",
        "INSERT INTO plain_docs VALUES (1, 5, 'a fox', '[1,0]'), (2, 6, 'fox fox', '[1,0]'), \
         (3, 7, 'dog', '[0,1]')",
        "CREATE INDEX plain_docs_body ON plain_docs USING fulltext (body)",
        "CREATE INDEX plain_docs_v ON plain_docs USING hnsw (v vector_l2_ops)",
        "CREATE TABLE saved_snippets (body TEXT, k INT)",
    ]);
    let script = [
        sql(
            "SELECT p.*, snippet(p.body, 'fox') AS sn FROM plain_docs p \
           WHERE search(p.body, 'fox') ORDER BY p.k LIMIT 1",
        )
        .names(&["k", "n", "body", "v", "sn"])
        .returns(&["1|5|a fox|[1,0]|a <mark>fox</mark>"]),
        sql(
            "SELECT snippet(p.body, 'fox') AS sn, p.* FROM plain_docs p \
           WHERE search(p.body, 'fox') ORDER BY p.k LIMIT 1",
        )
        .names(&["sn", "k", "n", "body", "v"])
        .returns(&["a <mark>fox</mark>|1|5|a fox|[1,0]"]),
        sql(
            "SELECT q.k, q.sn FROM (SELECT k, snippet(body, 'fox') AS sn, \
           search_score(body, 'fox') AS score FROM plain_docs WHERE search(body, 'fox') \
           ORDER BY score DESC LIMIT 1) q",
        )
        .names(&["k", "sn"])
        .types(&[23, 25])
        .returns(&["2|<mark>fox</mark> <mark>fox</mark>"]),
        sql(
            "INSERT INTO saved_snippets (body, k) SELECT snippet(body, 'fox'), k FROM plain_docs \
           WHERE search(body, 'fox') ORDER BY search_score(body, 'fox') DESC LIMIT 1 \
           RETURNING k, body",
        )
        .names(&["k", "body"])
        .types(&[23, 25])
        .returns(&["2|<mark>fox</mark> <mark>fox</mark>"]),
        sql("SELECT body FROM saved_snippets ORDER BY body")
            .returns(&["<mark>fox</mark> <mark>fox</mark>"]),
        sql(
            "SELECT snippet(p.body, 'fox') AS sn, p.k FROM plain_docs p \
           WHERE search(p.body, 'fox') ORDER BY p.v <-> '[1,0]', p.k LIMIT 1",
        )
        .names(&["sn", "k"])
        .types(&[25, 23])
        .returns(&["a <mark>fox</mark>|1"]),
        sql(
            "SELECT snippet(p.body, 'fox') AS sn, p.k FROM plain_docs p \
           WHERE search(p.body, 'fox') AND p.n IN (5, 6) \
           ORDER BY hybrid_score(search_score(p.body, 'fox'), \
           vector_score(p.v, '[1,0]')) DESC, p.k LIMIT 2",
        )
        .names(&["sn", "k"])
        .types(&[25, 23])
        .returns(&[
            "<mark>fox</mark> <mark>fox</mark>|2",
            "a <mark>fox</mark>|1",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2487.
#[test]
fn should_report_the_installed_vector_oid_in_a_snippet_star_row() {
    // Arrange
    // Act
    let observed = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for statement in [
            "CREATE EXTENSION IF NOT EXISTS vector",
            "CREATE TABLE plain_docs (k INT PRIMARY KEY, n INT, body TEXT, v VECTOR(2))",
            "INSERT INTO plain_docs VALUES (1, 5, 'a fox', '[1,0]')",
            "CREATE INDEX plain_docs_body ON plain_docs USING fulltext (body)",
        ] {
            session.rows(statement).await;
        }
        let vector_oid = crate::support_sql::installed_vector_oid(&fixture.cassie);
        let frames = session
            .frames(
                "SELECT p.*, snippet(p.body, 'fox') AS sn FROM plain_docs p \
                     WHERE search(p.body, 'fox')",
            )
            .await;
        let description = frames
            .iter()
            .find(|(tag, _)| *tag == b'T')
            .map(|(_, payload)| wire::parse_row_description(payload))
            .expect("RowDescription for the complete star row");
        (vector_oid, description, wire::data_rows(&frames))
    });

    // Assert
    let (vector_oid, description, rows) = observed;
    assert_eq!(
        description
            .iter()
            .map(|field| field.name.as_str())
            .collect::<Vec<_>>(),
        ["k", "n", "body", "v", "sn"]
    );
    assert_eq!(
        description
            .iter()
            .map(|field| field.type_oid)
            .collect::<Vec<_>>(),
        [23, 23, 25, vector_oid, 25]
    );
    assert_eq!(
        rows,
        vec![vec![
            Some("1".to_owned()),
            Some("5".to_owned()),
            Some("a fox".to_owned()),
            Some("[1,0]".to_owned()),
            Some("a <mark>fox</mark>".to_owned()),
        ]]
    );
}

/// Refs #2488.
#[test]
fn should_run_a_ranked_search_whose_condition_has_a_subquery() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE EXTENSION IF NOT EXISTS vector",
        "CREATE TABLE d (k INT PRIMARY KEY, g INT, n INT, body TEXT, v VECTOR(2))",
        "INSERT INTO d VALUES (1, 7, 5, 'a fox', '[1,0]'), (2, 7, 6, 'fox fox', NULL), (3, 8, \
         7, 'dog', '[0,1]')",
        "CREATE TABLE marks (mark INT)",
        "INSERT INTO marks VALUES (1), (3)",
        "CREATE INDEX d_b ON d USING fulltext (body)",
    ]);
    let script = [
        sql(
            "SELECT k, search_score(body, 'fox') AS s FROM d WHERE search(body, 'fox') \
             AND k IN (SELECT mark FROM marks) ORDER BY s DESC LIMIT 5",
        )
        .returns(&["1|0.5235483465015789"]),
        sql(
            "SELECT k, search_score(body, 'fox') AS s FROM d WHERE search(body, 'fox') \
             AND EXISTS (SELECT 1 FROM marks m WHERE m.mark = d.n - 4) ORDER BY s DESC LIMIT 5",
        )
        .returns(&["1|0.5235483465015789"]),
        sql(
            "SELECT k, search_score(body, 'fox') AS s FROM d WHERE search(body, 'fox') \
             AND k = (SELECT min(mark) FROM marks) ORDER BY s DESC LIMIT 5",
        )
        .returns(&["1|0.5235483465015789"]),
        sql(
            "SELECT k, search_score(body, 'fox') AS s FROM d WHERE search(body, 'fox') \
             AND k = (SELECT mark FROM marks) ORDER BY s DESC LIMIT 0",
        )
        .returns_nothing(),
        sql(
            "SELECT k, v <-> '[1,0]' AS s FROM d WHERE k IN (SELECT mark FROM marks) \
             ORDER BY s LIMIT 1",
        )
        .returns(&["1|0"]),
        sql(
            "SELECT count(*) FROM (SELECT _id, vector_distance(v, '[1,0]') AS s FROM d \
             WHERE k IN (SELECT mark FROM marks) ORDER BY s LIMIT 5) q",
        )
        .returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2183. A scalar `hybrid_score` does not filter its input rows
/// (`docs/vector-filtered-search-contract.md`), so `LIMIT` must not either.
#[test]
fn should_return_the_same_rows_from_unfiltered_hybrid_search_with_or_without_limit() {
    // Arrange
    let fixture = crate::support_sql_fixture::sql_fixture(
        "hybrid-limit-forms",
        &[
            "CREATE EXTENSION IF NOT EXISTS vector",
            "CREATE TABLE d (id INT PRIMARY KEY, body TEXT, e VECTOR(2))",
            "INSERT INTO d VALUES (1, 'red fox', '[1,0]'), (2, 'red red', NULL), (3, 'blue', \
             '[1,0]'), (4, 'red', '[0,1]')",
            "CREATE INDEX d_b ON d USING fulltext (body)",
        ],
    );
    let query = "SELECT id, hybrid_score(search_score(body, 'red'), vector_score(e, '[1,0]')) \
                 AS s FROM d ORDER BY s DESC";
    let ids = |sql: &str| {
        fixture
            .rows(sql)
            .into_iter()
            .map(|row| row[0].clone())
            .collect::<Vec<_>>()
    };

    // Act
    let unlimited = ids(query);
    let limited = ids(&format!("{query} LIMIT 10"));

    // Assert
    assert_eq!(unlimited.len(), 4, "every row is scored");
    assert_eq!(limited, unlimited);
}

/// Refs #2488. Each query runs without an index, with HNSW and with `IVFFlat`.
#[test]
fn should_run_ranked_vector_and_hybrid_reads_whose_condition_has_a_subquery() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE EXTENSION IF NOT EXISTS vector",
        "CREATE TABLE d (k INT PRIMARY KEY, n INT, body TEXT, v VECTOR(2) NOT NULL)",
        "INSERT INTO d VALUES (1, 5, 'a fox', '[1,0]'), (2, 6, 'fox fox', '[0.9,0]'), (3, 7, \
         'fox dog', '[0,1]')",
        "CREATE TABLE marks (mark INT)",
        "INSERT INTO marks VALUES (1), (3)",
        "CREATE INDEX d_b ON d USING fulltext (body)",
    ]);
    let conditions = [
        ("k IN (SELECT mark FROM marks)", vec!["3", "1"]),
        (
            "EXISTS (SELECT 1 FROM marks m WHERE m.mark = d.n - 4)",
            vec!["3", "1"],
        ),
        ("k = (SELECT max(mark) FROM marks)", vec!["3"]),
        (
            "k = (SELECT mark FROM marks m WHERE m.mark = d.n - 4)",
            vec!["3", "1"],
        ),
    ];
    let mut script = Vec::new();
    for (change, tag) in [
        ("SET search_path = public", "SET"),
        (
            "CREATE INDEX d_h ON d USING hnsw (v vector_l2_ops)",
            "CREATE INDEX",
        ),
        ("DROP INDEX d_h", "DROP INDEX"),
        (
            "CREATE INDEX d_i ON d USING ivfflat (v vector_l2_ops) WITH (lists = 1)",
            "CREATE INDEX",
        ),
    ] {
        script.push(sql(change).completes(tag));
        for (condition, rows) in &conditions {
            let ranked = format!("SELECT k FROM d WHERE {condition} ORDER BY v <-> '[0,1]'");
            script.push(sql(&format!("{ranked} LIMIT 5")).returns(rows));
            script.push(sql(&format!("{ranked} LIMIT 1")).returns(&rows[..1]));
            script.push(sql(&format!("{ranked} LIMIT 0")).returns_nothing());
            let hybrid = format!(
                "SELECT k FROM d WHERE search(body, 'fox') AND {condition} ORDER BY \
                 hybrid_score(search_score(body, 'fox'), vector_score(v, '[0,1]')) DESC"
            );
            script.push(sql(&format!("{hybrid} LIMIT 5")).returns(rows));
            script.push(sql(&format!("{hybrid} LIMIT 0")).returns_nothing());
        }
    }

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
