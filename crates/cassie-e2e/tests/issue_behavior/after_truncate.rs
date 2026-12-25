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
