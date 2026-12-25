use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;

const SEARCH: &str =
    "SELECT id, search_score(body, 'alpha') AS score FROM docs WHERE search(body, 'alpha')";

/// The statistics of the truncated table get into the cache that all sessions share, and the
/// rows of other sessions then score 0. Memory mode does not use this cache.
/// Found in the review of #2626.
#[test]
fn should_keep_the_search_scores_of_other_sessions_beside_a_truncated_table() {
    // Arrange
    let path = crate::support_sql::data_dir("search_beside_truncate");
    let config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    let cassie = Cassie::new_with_data_dir_and_config(&path, config).expect("local server");
    cassie.startup().expect("server startup");
    let owner = cassie.create_session("root", None);
    let other = cassie.create_session("root", None);
    for statement in [
        "CREATE TABLE docs (id INT PRIMARY KEY, body TEXT)",
        "INSERT INTO docs VALUES (1, 'alpha beta'), (2, 'alpha alpha gamma'), (3, 'delta')",
        "BEGIN ISOLATION LEVEL REPEATABLE READ",
        "TRUNCATE docs",
    ] {
        cassie
            .execute_sql(&owner, statement, vec![])
            .expect(statement);
    }

    // Act
    let truncated = cassie.execute_sql(&owner, SEARCH, vec![]).expect("search");
    let beside = cassie.execute_sql(&other, SEARCH, vec![]).expect("search");

    // Assert
    assert_eq!(truncated.rows().len(), 0);
    assert_eq!(beside.rows().len(), 2);
    for row in beside.rows() {
        assert!(
            matches!(row[1], Value::Float64(score) if score > 0.0),
            "{row:?}"
        );
    }
    let _ = std::fs::remove_dir_all(path);
}

/// A committed posting list is also private to the original rows when a
/// transaction has replaced the table with an empty generation.
#[test]
fn should_ignore_committed_text_and_vector_candidates_after_a_private_truncate() {
    // Arrange
    let config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory server");
    cassie.startup().expect("server startup");
    let owner = cassie.create_session("root", None);
    let other = cassie.create_session("root", None);
    for statement in [
        "CREATE EXTENSION vector",
        "CREATE TABLE docs (id INT PRIMARY KEY, body TEXT, e VECTOR(3))",
        "INSERT INTO docs VALUES (1, 'alpha beta', '[1,0,0]')",
        "CREATE INDEX docs_body ON docs USING fulltext (body)",
        "CREATE INDEX docs_e ON docs USING hnsw (e vector_l2_ops)",
        "BEGIN ISOLATION LEVEL REPEATABLE READ",
        "TRUNCATE docs",
    ] {
        cassie
            .execute_sql(&owner, statement, vec![])
            .expect(statement);
    }

    // Act
    let searches = [
        SEARCH,
        "SELECT id, search_score(body, 'alpha') AS score FROM docs WHERE search(body, 'alpha') ORDER BY score DESC LIMIT 1",
        "SELECT id, e <-> '[1,0,0]' AS distance FROM docs ORDER BY distance LIMIT 1",
    ];
    let read = |session, sql| cassie.execute_sql(session, sql, vec![]).expect(sql);
    let private = searches.map(|sql| read(&owner, sql));
    let committed = searches.map(|sql| read(&other, sql));
    let _ = read(&owner, "ROLLBACK");
    let restored = searches.map(|sql| read(&owner, sql));

    // Assert
    for ((private, committed), restored) in private.iter().zip(&committed).zip(&restored) {
        assert_eq!(private.rows(), Vec::<Vec<Value>>::new());
        assert_eq!(committed.rows().len(), 1);
        assert_eq!(restored.rows(), committed.rows());
    }
}
