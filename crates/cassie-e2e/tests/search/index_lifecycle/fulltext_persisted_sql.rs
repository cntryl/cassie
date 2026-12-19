use super::support_sql as support;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;
use cassie_runtime::controls::test_pause::scoring::QueryScoringTestBoundary;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::CassieError;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn should_score_case_sensitive_terms_from_persisted_fulltext_index() {
    // Arrange
    std::env::set_var("CASSIE_EXECUTION_RESULT_CACHE_ENABLED", "false");
    let cassie = support::new_in_memory_cassie().expect("create Cassie");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE persisted_case_docs (body TEXT)",
            vec![],
        )
        .expect("create case-sensitive search table");
    for body in ["The Rust compiler is fast", "a rust tool"] {
        cassie
            .execute_sql(
                &session,
                "INSERT INTO persisted_case_docs (body) VALUES ($1)",
                vec![Value::String(body.to_string())],
            )
            .expect("insert case-sensitive search row");
    }
    cassie
            .execute_sql(
                &session,
                "CREATE INDEX persisted_case_body_idx ON persisted_case_docs USING fulltext (body) WITH (case_folding = 'false')",
                vec![],
            )
            .expect("create case-sensitive fulltext index");

    // Act
    let result = cassie
            .execute_sql(
                &session,
                "SELECT body, search_score(body, 'Rust') AS score FROM persisted_case_docs WHERE search(body, 'Rust')",
                vec![],
            )
            .expect("query exact-case persisted term");

    // Assert
    assert_eq!(result.rows().len(), 1);
    assert_eq!(
        result.rows()[0][0],
        Value::String("The Rust compiler is fast".to_string())
    );
    assert!(matches!(result.rows()[0][1], Value::Float64(score) if score > 0.0));
}

#[test]
fn should_read_persisted_postings_before_fetching_candidate_rows() {
    // Arrange
    std::env::set_var("CASSIE_EXECUTION_RESULT_CACHE_ENABLED", "false");
    let cassie = support::new_in_memory_cassie().expect("create Cassie");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE persisted_search_docs (title TEXT, body TEXT)",
            vec![],
        )
        .expect("create search table");
    for (title, body) in [
        ("first", "alpha beta"),
        ("second", "bravo charlie"),
        ("third", "alpha alpha delta"),
    ] {
        cassie
            .execute_sql(
                &session,
                "INSERT INTO persisted_search_docs (title, body) VALUES ($1, $2)",
                vec![
                    Value::String(title.to_string()),
                    Value::String(body.to_string()),
                ],
            )
            .expect("insert search row");
    }
    cassie
        .execute_sql(
            &session,
            "CREATE INDEX persisted_search_body_idx ON persisted_search_docs USING fulltext (body)",
            vec![],
        )
        .expect("create fulltext index");
    let before = cassie.metrics();

    // Act
    let result = cassie
            .execute_sql(
                &session,
                "SELECT id, title, snippet(body, $1) AS excerpt, search_score(body, $1) AS score FROM persisted_search_docs WHERE search(body, $1) LIMIT 1",
                vec![Value::String("alpha".to_string())],
            )
            .expect("query persisted postings");
    let after = cassie.metrics();

    // Assert
    assert_eq!(result.rows().len(), 1);
    assert!(matches!(result.rows()[0][0], Value::String(_)));
    assert!(
        matches!(&result.rows()[0][2], Value::String(excerpt) if excerpt.contains("<mark>alpha</mark>"))
    );
    assert!(matches!(result.rows()[0][3], Value::Float64(score) if score > 0.0));
    assert!(
        after["search"]["posting_reads_total"].as_u64().unwrap()
            > before["search"]["posting_reads_total"].as_u64().unwrap()
    );
    assert_eq!(
        after["search"]["candidate_row_fetches_total"]
            .as_u64()
            .unwrap()
            - before["search"]["candidate_row_fetches_total"]
                .as_u64()
                .unwrap(),
        1
    );
    assert_eq!(
        after["search"]["row_scan_fallback_total"].as_u64(),
        before["search"]["row_scan_fallback_total"].as_u64()
    );
}

#[test]
fn should_match_row_baseline_scores_from_persisted_postings() {
    // Arrange
    std::env::set_var("CASSIE_EXECUTION_RESULT_CACHE_ENABLED", "false");
    let cassie = support::new_in_memory_cassie().expect("create Cassie");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE persisted_score_docs (body TEXT)",
            vec![],
        )
        .expect("create score table");
    for body in ["alpha beta", "alpha alpha alpha beta", "beta gamma"] {
        cassie
            .execute_sql(
                &session,
                "INSERT INTO persisted_score_docs (body) VALUES ($1)",
                vec![Value::String(body.to_string())],
            )
            .expect("insert score row");
    }
    let sql = "SELECT id, search_score(body, $1) AS score FROM persisted_score_docs WHERE search(body, $1) ORDER BY score DESC LIMIT 2";
    let query_params = || vec![Value::String("alpha beta".to_string())];
    let baseline = cassie
        .execute_sql(&session, sql, query_params())
        .expect("execute row baseline");
    cassie
        .execute_sql(
            &session,
            "CREATE INDEX persisted_score_body_idx ON persisted_score_docs USING fulltext (body)",
            vec![],
        )
        .expect("create score index");
    let before = cassie.metrics();

    // Act
    let persisted = cassie
        .execute_sql(&session, sql, query_params())
        .expect("execute persisted score query");
    let after = cassie.metrics();

    // Assert
    assert_eq!(persisted.rows(), baseline.rows());
    assert!(
        after["search"]["posting_reads_total"].as_u64().unwrap()
            > before["search"]["posting_reads_total"].as_u64().unwrap()
    );
    assert_eq!(
        after["search"]["candidate_row_fetches_total"].as_u64(),
        before["search"]["candidate_row_fetches_total"].as_u64()
    );
}

#[test]
fn should_apply_structured_predicates_only_to_posting_candidates() {
    // Arrange
    std::env::set_var("CASSIE_EXECUTION_RESULT_CACHE_ENABLED", "false");
    let cassie = support::new_in_memory_cassie().expect("create Cassie");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE persisted_filter_docs (category TEXT, body TEXT)",
            vec![],
        )
        .expect("create filtered table");
    for (category, body) in [
        ("keep", "alpha beta"),
        ("drop", "alpha gamma"),
        ("keep", "bravo delta"),
    ] {
        cassie
            .execute_sql(
                &session,
                "INSERT INTO persisted_filter_docs (category, body) VALUES ($1, $2)",
                vec![
                    Value::String(category.to_string()),
                    Value::String(body.to_string()),
                ],
            )
            .expect("insert filtered row");
    }
    cassie
        .execute_sql(
            &session,
            "CREATE INDEX persisted_filter_body_idx ON persisted_filter_docs USING fulltext (body)",
            vec![],
        )
        .expect("create filtered index");
    cassie
        .execute_sql(
            &session,
            "CREATE INDEX persisted_filter_category_idx ON persisted_filter_docs (category)",
            vec![],
        )
        .expect("create category index");
    let before = cassie.metrics();

    // Act
    let result = cassie
            .execute_sql(
                &session,
                "SELECT id, category, search_score(body, $1) AS score FROM persisted_filter_docs WHERE search(body, $1) AND category = $2",
                vec![
                    Value::String("alpha".to_string()),
                    Value::String("keep".to_string()),
                ],
            )
            .expect("query filtered postings");
    let after = cassie.metrics();

    // Assert
    assert_eq!(result.rows().len(), 1);
    assert_eq!(result.rows()[0][1], Value::String("keep".to_string()));
    assert_eq!(
        after["search"]["candidate_row_fetches_total"]
            .as_u64()
            .unwrap()
            - before["search"]["candidate_row_fetches_total"]
                .as_u64()
                .unwrap(),
        1
    );
}

#[test]
fn should_prefilter_fulltext_candidates_with_integer_parameter_on_float_index() {
    // Arrange
    std::env::set_var("CASSIE_EXECUTION_RESULT_CACHE_ENABLED", "false");
    let cassie = support::new_in_memory_cassie().expect("create Cassie");
    let session = cassie.create_session("tester", None);
    for sql in [
            "CREATE TABLE persisted_float_filter_docs (rating FLOAT, body TEXT)",
            "CREATE INDEX persisted_float_filter_rating_idx ON persisted_float_filter_docs (rating)",
            "INSERT INTO persisted_float_filter_docs (rating, body) VALUES (5, 'alpha beta')",
            "INSERT INTO persisted_float_filter_docs (rating, body) VALUES (7, 'alpha gamma')",
            "CREATE INDEX persisted_float_filter_body_idx ON persisted_float_filter_docs USING fulltext (body)",
        ] {
            cassie.execute_sql(&session, sql, vec![]).expect(sql);
        }

    // Act
    let result = cassie
            .execute_sql(
                &session,
                "SELECT rating, search_score(body, $1) AS score FROM persisted_float_filter_docs WHERE search(body, $1) AND rating = $2",
                vec![Value::String("alpha".to_string()), Value::Int64(5)],
            )
            .expect("query float-filtered postings");
    let after = cassie.metrics();

    // Assert
    let ratings = result
        .rows()
        .iter()
        .map(|row| row[0].clone())
        .collect::<Vec<_>>();
    assert_eq!(ratings, vec![Value::Float64(5.0)]);
    assert_eq!(
        after["search"]["retrieval_fallback_reasons"]["authoritative_row_scan"],
        serde_json::Value::Null
    );
}

#[test]
fn should_keep_both_signed_zeros_in_fulltext_scalar_prefilter() {
    // Arrange
    std::env::set_var("CASSIE_EXECUTION_RESULT_CACHE_ENABLED", "false");
    let cassie = support::new_in_memory_cassie().expect("create Cassie");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE signed_zero_filter_docs (rating FLOAT, body TEXT)",
            vec![],
        )
        .expect("create float-filtered documents");
    for (rating, body) in [
        (-0.0, "alpha negative"),
        (0.0, "alpha positive"),
        (1.0, "alpha other"),
    ] {
        cassie
            .execute_sql(
                &session,
                "INSERT INTO signed_zero_filter_docs (rating, body) VALUES ($1, $2)",
                vec![Value::Float64(rating), Value::String(body.to_owned())],
            )
            .expect("insert signed-zero document");
    }
    cassie
        .execute_sql(
            &session,
            "CREATE INDEX signed_zero_filter_rating_idx ON signed_zero_filter_docs (rating)",
            vec![],
        )
        .expect("create float scalar index");
    cassie
            .execute_sql(
                &session,
                "CREATE INDEX signed_zero_filter_body_idx ON signed_zero_filter_docs USING fulltext (body)",
                vec![],
            )
            .expect("create fulltext index");

    // Act
    let before = cassie.metrics();
    let result = cassie
            .execute_sql(
                &session,
                "SELECT body, search_score(body, $1) AS score FROM signed_zero_filter_docs WHERE search(body, $1) AND rating = $2",
                vec![Value::String("alpha".to_owned()), Value::Float64(0.0)],
            )
            .expect("query signed-zero fulltext matches");
    let after = cassie.metrics();

    // Assert
    let mut bodies = result
        .rows()
        .iter()
        .map(|row| row[0].clone())
        .collect::<Vec<_>>();
    bodies.sort_by_key(|value| format!("{value:?}"));
    assert_eq!(
        bodies,
        vec![
            Value::String("alpha negative".to_owned()),
            Value::String("alpha positive".to_owned())
        ]
    );
    assert_eq!(
        after["search"]["candidate_row_fetches_total"]
            .as_u64()
            .unwrap()
            - before["search"]["candidate_row_fetches_total"]
                .as_u64()
                .unwrap(),
        2
    );
}

#[test]
fn should_keep_null_trailing_index_keys_in_fulltext_prefilter() {
    // Arrange
    std::env::set_var("CASSIE_EXECUTION_RESULT_CACHE_ENABLED", "false");
    let cassie = support::new_in_memory_cassie().expect("create Cassie");
    let session = cassie.create_session("tester", None);
    for sql in [
            "CREATE TABLE persisted_nullable_filter_docs (category TEXT, label TEXT, body TEXT)",
            "INSERT INTO persisted_nullable_filter_docs (category, label, body) VALUES ('keep', 'named', 'alpha beta')",
            "INSERT INTO persisted_nullable_filter_docs (category, label, body) VALUES ('keep', NULL, 'alpha gamma')",
            "CREATE INDEX persisted_nullable_filter_body_idx ON persisted_nullable_filter_docs USING fulltext (body)",
            "CREATE INDEX persisted_nullable_filter_category_idx ON persisted_nullable_filter_docs (category, label)",
        ] {
            cassie.execute_sql(&session, sql, vec![]).expect(sql);
        }

    // Act
    let mut labels = cassie
            .execute_sql(
                &session,
                "SELECT label, search_score(body, $1) AS score FROM persisted_nullable_filter_docs WHERE search(body, $1) AND category = $2",
                vec![
                    Value::String("alpha".to_string()),
                    Value::String("keep".to_string()),
                ],
            )
            .expect("query nullable-filtered postings")
            .rows()
            .iter()
            .map(|row| row[0].clone())
            .collect::<Vec<_>>();
    let after = cassie.metrics();
    labels.sort_by(|left, right| format!("{left:?}").cmp(&format!("{right:?}")));

    // Assert
    assert_eq!(
        labels,
        vec![Value::Null, Value::String("named".to_string())]
    );
    assert_eq!(
        after["search"]["retrieval_fallback_reasons"]["authoritative_row_scan"],
        serde_json::Value::Null
    );
}

#[test]
fn should_overlay_transaction_mutations_on_fulltext_fallback() {
    // Arrange
    std::env::set_var("CASSIE_EXECUTION_RESULT_CACHE_ENABLED", "false");
    let cassie = support::new_in_memory_cassie().expect("create Cassie");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE persisted_tx_docs (title TEXT, body TEXT)",
            vec![],
        )
        .expect("create transaction table");
    for title in ["keep", "change", "remove"] {
        cassie
            .execute_sql(
                &session,
                "INSERT INTO persisted_tx_docs (title, body) VALUES ($1, $2)",
                vec![
                    Value::String(title.to_string()),
                    Value::String("alpha".to_string()),
                ],
            )
            .expect("insert transaction row");
    }
    cassie
        .execute_sql(
            &session,
            "CREATE INDEX persisted_tx_body_idx ON persisted_tx_docs USING fulltext (body)",
            vec![],
        )
        .expect("create transaction index");
    cassie
        .execute_sql(&session, "BEGIN", vec![])
        .expect("begin transaction");
    cassie
        .execute_sql(
            &session,
            "UPDATE persisted_tx_docs SET body = $1 WHERE title = $2",
            vec![
                Value::String("bravo".to_string()),
                Value::String("change".to_string()),
            ],
        )
        .expect("update transaction row");
    cassie
        .execute_sql(
            &session,
            "DELETE FROM persisted_tx_docs WHERE title = $1",
            vec![Value::String("remove".to_string())],
        )
        .expect("delete transaction row");
    cassie
        .execute_sql(
            &session,
            "INSERT INTO persisted_tx_docs (title, body) VALUES ($1, $2)",
            vec![
                Value::String("new".to_string()),
                Value::String("alpha".to_string()),
            ],
        )
        .expect("insert transaction overlay");
    let before = cassie.metrics();

    // Act
    let result = cassie
            .execute_sql(
                &session,
                "SELECT id, title, search_score(body, $1) AS score FROM persisted_tx_docs WHERE search(body, $1)",
                vec![Value::String("alpha".to_string())],
            )
            .expect("query transaction overlay");
    let after = cassie.metrics();

    // Assert
    let mut titles = result
        .rows()
        .iter()
        .filter_map(|row| row.get(1).and_then(Value::as_str))
        .collect::<Vec<_>>();
    titles.sort_unstable();
    assert_eq!(titles, vec!["keep", "new"]);
    assert!(
        after["search"]["row_scan_fallback_total"].as_u64().unwrap()
            > before["search"]["row_scan_fallback_total"]
                .as_u64()
                .unwrap()
    );
    cassie
        .execute_sql(&session, "ROLLBACK", vec![])
        .expect("rollback transaction");
}

// Only fixture writes use ordinary executor controls. The scoring request below
// still enters execute_sql on the same Cassie configured with exactly 1024 bytes.
fn scoring_fixture_setup(cassie: &Cassie, sql: &str, parameters: Vec<Value>) {
    let plan = cassie
        .compile_sql_physical_plan_for_diagnostics(sql)
        .expect("compile scoring fixture setup");
    let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
        &cassie::config::CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );
    let output = cassie::executor::run_with_controls(cassie, &plan, parameters, &controls)
        .expect("execute scoring fixture setup");
    drop(output);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_enforce_memory_budget_during_persisted_fulltext_scoring() {
    // Arrange
    let mut config = CassieRuntimeConfig::from_env().expect("runtime config");
    config.limits.query_memory_budget_bytes = 1_024;
    config.limits.execution_result_cache_enabled =
        cassie::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("create Cassie");
    let session = cassie.create_session("tester", None);
    scoring_fixture_setup(
        &cassie,
        "CREATE TABLE persisted_memory_docs (body TEXT)",
        vec![],
    );
    for index in 0..20 {
        scoring_fixture_setup(
            &cassie,
            "INSERT INTO persisted_memory_docs (body) VALUES ($1)",
            vec![Value::String(format!(
                "alpha fixture token number {index} with bounded candidate statistics"
            ))],
        );
    }
    scoring_fixture_setup(
        &cassie,
        "CREATE INDEX persisted_memory_body_idx ON persisted_memory_docs USING fulltext (body)",
        vec![],
    );

    let query = "SELECT id, search_score(body, $1) AS score FROM persisted_memory_docs WHERE search(body, $1) ORDER BY score DESC LIMIT 5";
    let plan = cassie
        .compile_sql_physical_plan_for_diagnostics(query)
        .expect("compile persisted scoring control");
    let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
        &cassie::config::CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );
    let positive_scan_before = cassie.midge.query_scan_entries_for_diagnostics();
    let positive_before = cassie.metrics();
    let positive = cassie::executor::run_with_controls(
        &cassie,
        &plan,
        vec![Value::String("alpha".to_string())],
        &controls,
    )
    .expect("ordinary control reaches persisted scoring");
    assert_eq!(positive.rows().len(), 5);
    assert!(cassie.midge.query_scan_entries_for_diagnostics() > positive_scan_before);
    assert!(
        cassie.metrics()["search"]["posting_reads_total"]
            .as_u64()
            .expect("persisted posting reads")
            > positive_before["search"]["posting_reads_total"]
                .as_u64()
                .expect("baseline posting reads")
    );
    assert_eq!(
        cassie.metrics()["search"]["row_scan_fallback_total"],
        positive_before["search"]["row_scan_fallback_total"]
    );
    drop(positive);
    assert_eq!(controls.current_query_memory_bytes(), 0);

    // Act: the actual SQL request still owns its original 1024-byte admission budget.
    let error = cassie
        .execute_sql(&session, query, vec![Value::String("alpha".to_string())])
        .expect_err("actual SQL request must reject its configured memory budget");

    // Assert
    assert!(matches!(error, CassieError::ResourceLimit(_)));
    assert_eq!(
        cassie.metrics()["query"]["current_accounted_memory_bytes"],
        0
    );

    // Arrange: isolate persisted loading from the separately checked SQL admission.
    let restricted_limits = cassie::config::CassieRuntimeLimits {
        query_memory_budget_bytes: 1_024,
        ..cassie::config::CassieRuntimeLimits::default()
    };
    let restricted = cassie_runtime::controls::QueryExecutionControls::from_limits(
        &restricted_limits,
        std::time::Instant::now(),
    );
    let scan_before = cassie.midge.query_scan_entries_for_diagnostics();
    let before = cassie.metrics();

    // Act: the identical plan must reach real persisted work at the executor boundary.
    let error = cassie::executor::run_with_controls(
        &cassie,
        &plan,
        vec![Value::String("alpha".to_string())],
        &restricted,
    )
    .expect_err("persisted fulltext loading must exceed the same 1024-byte budget");
    let error = CassieError::from(error);
    let after = cassie.metrics();

    // Assert
    assert_eq!(restricted.query_memory_budget_bytes, 1_024);
    assert!(matches!(error, CassieError::ResourceLimit(_)), "{error}");
    assert!(
        cassie.midge.query_scan_entries_for_diagnostics() > scan_before,
        "low-memory executor must reach persisted loading before rejecting"
    );
    assert_eq!(restricted.current_query_memory_bytes(), 0);
    assert_eq!(after["search"]["count"], before["search"]["count"]);
    assert_eq!(
        after["search"]["row_scan_fallback_total"],
        before["search"]["row_scan_fallback_total"]
    );
}

#[test]
fn should_reload_explicit_local_fulltext_index_after_restart() {
    // Arrange
    let directory = crate::support_temp_dirs::IsolatedDataDir::new("fulltext-restart");
    let mut config =
        support::with_test_root_password(CassieRuntimeConfig::from_env().expect("config"));
    config.limits.execution_result_cache_enabled =
        cassie::config::ExecutionResultCacheEnabled::disabled();
    {
        let cassie = Cassie::new_local_with_data_dir_and_config(directory.path(), config.clone())
            .expect("open explicit local Cassie");
        cassie.startup().expect("start local Cassie");
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(
                &session,
                "CREATE TABLE local_restart_docs (body TEXT)",
                vec![],
            )
            .expect("create table");
        cassie.execute_sql(&session, "INSERT INTO local_restart_docs (body) VALUES ('alpha beta'), ('bravo'), ('charlie')", vec![]).expect("insert documents");
        cassie
            .execute_sql(
                &session,
                "CREATE INDEX local_restart_idx ON local_restart_docs USING fulltext (body)",
                vec![],
            )
            .expect("create index");
    }
    let cassie = Cassie::new_local_with_data_dir_and_config(directory.path(), config)
        .expect("reopen explicit local Cassie");
    cassie.startup().expect("reload catalog and index");
    let session = cassie.create_session("tester", None);
    let collection = support::canonical_test_collection(&cassie, "local_restart_docs");
    let before = cassie.metrics();

    // Act
    let result = cassie.execute_sql(&session, "SELECT body, search_score(body, 'alpha') AS score FROM local_restart_docs WHERE search(body, 'alpha') LIMIT 1", vec![]);
    let after = cassie.metrics();

    // Assert
    assert!(cassie
        .catalog
        .get_index(&collection, "local_restart_idx")
        .is_some());
    let result = result.expect("query reloaded index");
    assert_eq!(result.rows().len(), 1);
    assert_eq!(result.rows()[0][0], Value::String("alpha beta".into()));
    assert!(matches!(result.rows()[0][1], Value::Float64(score) if score > 0.0));
    assert!(
        after["search"]["posting_reads_total"].as_u64().unwrap()
            > before["search"]["posting_reads_total"].as_u64().unwrap()
    );
    assert_eq!(
        after["search"]["row_scan_fallback_total"].as_u64(),
        before["search"]["row_scan_fallback_total"].as_u64()
    );
}

#[test]
fn should_cancel_persisted_fulltext_scoring_at_a_candidate_boundary() {
    // Arrange
    let directory = crate::support_temp_dirs::IsolatedDataDir::new("fulltext-cancellation");
    let mut config =
        support::with_test_root_password(CassieRuntimeConfig::from_env().expect("config"));
    config.limits.execution_result_cache_enabled =
        cassie::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Arc::new(
        Cassie::new_local_with_data_dir_and_config(directory.path(), config)
            .expect("create explicit local Cassie"),
    );
    cassie.startup().expect("start local cancellation fixture");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE persisted_cancel_docs (body TEXT)",
            vec![],
        )
        .expect("create cancellation table");
    let rows = (0..3)
        .map(|index| {
            (
                Some(format!("cancel-{index:05}")),
                serde_json::json!({"body": format!("alpha beta candidate {index:05}")}),
            )
        })
        .collect();
    cassie
        .midge
        .put_fresh_documents("persisted_cancel_docs", rows)
        .expect("seed cancellation rows");
    cassie
        .execute_sql(
            &session,
            "CREATE INDEX persisted_cancel_body_idx ON persisted_cancel_docs USING fulltext (body)",
            vec![],
        )
        .expect("create cancellation index");
    let before = cassie.metrics();
    let mut cancellation = QueryCancellationHandle::new();
    let (selected, resume) =
        cancellation.pause_after_scored_candidate(QueryScoringTestBoundary::PersistedFulltext);
    let query_cancellation = cancellation.clone();
    let query_cassie = Arc::clone(&cassie);
    let query = std::thread::spawn(move || {
        let session = query_cassie.create_session("tester", None);
        let result = query_cassie.execute_sql_with_cancellation(
                &session,
                "SELECT id, search_score(body, $1) AS score FROM persisted_cancel_docs WHERE search(body, $1) ORDER BY score DESC LIMIT 20",
                vec![Value::String("alpha beta".to_string())],
                &query_cancellation,
            );
        let after = query_cassie.metrics();
        let recovery = query_cassie.execute_sql(
            &session,
            "SELECT id, search_score(body, $1) AS score FROM persisted_cancel_docs WHERE search(body, $1) ORDER BY score DESC LIMIT 20",
            vec![Value::String("alpha beta".to_string())],
        );
        (result, after, recovery)
    });

    // Act
    let reached = selected.recv_timeout(Duration::from_secs(10));
    let canceled_before_boundary = cancellation.is_canceled();
    cancellation.cancel();
    let _ = resume.send(());
    let (result, after, recovery) = query.join().expect("query thread");

    // Assert
    reached.expect("persisted full-text candidate was scored and retained");
    assert!(!canceled_before_boundary);
    assert!(matches!(result, Err(CassieError::QueryCanceled)));
    assert_eq!(after["query"]["current_accounted_memory_bytes"], 0);
    assert_eq!(after["runtime"]["running_queries"], 0);
    assert_eq!(after["runtime"]["active_operator_workers"], 0);
    assert_eq!(
        after["query"]["rows_returned_total"],
        before["query"]["rows_returned_total"]
    );
    assert_eq!(recovery.expect("same-session recovery").rows().len(), 3);
    drop(session);
    drop(cassie);
}
