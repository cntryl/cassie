use cassie::app::Cassie;
use cassie::catalog::{canonical_relation_name, DEFAULT_SCHEMA};
use cassie::types::Value;
use cassie_storage::adapter::StorageFamily;
use cntryl_midge::{TransactionMode, WriteOptions};

use super::support_executor as support;
use support::{create_text_collection, data_dir, fulltext_index, put_document, put_fulltext_index};

const COLLECTION: &str = "fulltext_index_completeness";
const INDEX: &str = "fulltext_body_idx";

fn seed_index(path: &str, documents: impl IntoIterator<Item = (String, String)>) -> Cassie {
    seed_index_with_storage(Some(path), documents)
}

fn seed_memory_index(documents: impl IntoIterator<Item = (String, String)>) -> Cassie {
    seed_index_with_storage(None, documents)
}

fn seed_index_with_storage(
    path: Option<&str>,
    documents: impl IntoIterator<Item = (String, String)>,
) -> Cassie {
    let cassie = match path {
        Some(path) => Cassie::new_with_data_dir(path).expect("create Cassie"),
        None => crate::support_sql::new_in_memory_cassie().expect("create Cassie"),
    };
    install_index(&cassie, documents);
    cassie
}

fn install_index(cassie: &Cassie, documents: impl IntoIterator<Item = (String, String)>) {
    cassie.startup().expect("start Cassie");
    let collection = canonical_relation_name("postgres", DEFAULT_SCHEMA, COLLECTION);
    create_text_collection(cassie, &collection, &["id", "body"]);
    for (id, body) in documents {
        put_document(cassie, &collection, &id, serde_json::json!({"body": body}));
    }
    put_fulltext_index(cassie, &collection, INDEX, "body", &[]);
    cassie
        .catalog
        .register_index(fulltext_index(&collection, INDEX, "body", &[]));
}

fn artifacts_with_magic(cassie: &Cassie, magic: [u8; 4]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let prefix = cassie
        .midge
        .fulltext_artifact_prefix_for_diagnostics(COLLECTION, INDEX)
        .expect("fulltext artifact prefix");
    cassie
        .midge
        .raw_scan_prefix(StorageFamily::Data, &prefix)
        .expect("fulltext artifacts")
        .into_iter()
        .filter(|(_, value)| value.starts_with(&magic))
        .collect()
}

fn delete_data_key(cassie: &Cassie, key: Vec<u8>) {
    let mut tx = cassie
        .midge
        .data_tx(TransactionMode::ReadWrite)
        .expect("data transaction");
    tx.delete(key).expect("delete data key");
    tx.commit(WriteOptions::strict()).expect("commit deletion");
}

fn replace_artifact(cassie: &Cassie, magic: [u8; 4], replacement: Vec<u8>) {
    let (key, _) = artifacts_with_magic(cassie, magic)
        .into_iter()
        .next()
        .expect("artifact record");
    let mut tx = cassie
        .midge
        .data_tx(TransactionMode::ReadWrite)
        .expect("data transaction");
    tx.put(key, replacement, None).expect("replace artifact");
    tx.commit(WriteOptions::strict())
        .expect("commit artifact replacement");
}

fn search(cassie: &Cassie, sql: &str) -> cassie_runtime::QueryResult {
    cassie
        .execute_sql(&cassie.create_session("tester", None), sql, vec![])
        .expect("fulltext query")
}

fn fallback_count(cassie: &Cassie, reason: &str) -> u64 {
    cassie.metrics()["search"]["retrieval_fallback_reasons"][reason]
        .as_u64()
        .unwrap_or_default()
}

fn long_document_id(index: usize) -> String {
    format!("{index:03}-{}", format!("{index:03}").repeat(300))
}

#[test]
fn should_fallback_when_one_posting_block_is_missing_among_valid_blocks() {
    // Arrange
    let path = data_dir("fulltext_missing_posting_block");
    let documents = (0..96).map(|index| (long_document_id(index), "alpha".to_string()));
    let cassie = seed_memory_index(documents);
    let blocks = artifacts_with_magic(&cassie, *b"FTB1");
    assert!(blocks.len() > 1, "fixture must span posting blocks");
    delete_data_key(&cassie, blocks[1].0.clone());
    let before = fallback_count(&cassie, "invalid_persisted_artifact");

    // Act
    let result = search(
        &cassie,
        "SELECT _id, search_score(body, 'alpha') AS score FROM fulltext_index_completeness WHERE search(body, 'alpha') ORDER BY score DESC LIMIT 100",
    );

    // Assert
    assert_eq!(result.rows().len(), 96);
    assert!(fallback_count(&cassie, "invalid_persisted_artifact") > before);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_fallback_when_a_candidate_is_missing_document_statistics() {
    // Arrange
    let path = data_dir("fulltext_missing_document_stats");
    let cassie = seed_memory_index([
        ("d1".to_string(), "alpha".to_string()),
        ("d2".to_string(), "alpha".to_string()),
    ]);
    let stats = artifacts_with_magic(&cassie, *b"FTD2");
    delete_data_key(&cassie, stats[0].0.clone());
    let before = fallback_count(&cassie, "invalid_persisted_artifact");

    // Act
    let result = search(
        &cassie,
        "SELECT _id, search_score(body, 'alpha') AS score FROM fulltext_index_completeness WHERE search(body, 'alpha') ORDER BY score DESC LIMIT 10",
    );

    // Assert
    assert_eq!(result.rows().len(), 2);
    assert!(fallback_count(&cassie, "invalid_persisted_artifact") > before);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_fallback_before_top_k_publishes_a_dangling_candidate() {
    // Arrange
    let path = data_dir("fulltext_dangling_candidate");
    let cassie = seed_memory_index([
        ("d1".to_string(), "alpha".to_string()),
        ("d2".to_string(), "alpha".to_string()),
    ]);
    let source_key = cassie
        .midge
        .raw_scan_prefix(StorageFamily::Data, b"")
        .expect("data records")
        .into_iter()
        .find(|(_, value)| value.starts_with(b"CRB1"))
        .map(|(key, _)| key)
        .expect("source row");
    delete_data_key(&cassie, source_key);
    let before = fallback_count(&cassie, "missing_candidate_row");

    // Act
    let result = search(
        &cassie,
        "SELECT _id, search_score(body, 'alpha') AS score FROM fulltext_index_completeness WHERE search(body, 'alpha') ORDER BY score DESC LIMIT 10",
    );

    // Assert
    assert_eq!(result.rows().len(), 1);
    assert!(fallback_count(&cassie, "missing_candidate_row") > before);
    assert!(matches!(result.rows()[0][0], Value::String(_)));
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_rebuild_a_malformed_term_record_during_startup() {
    // Arrange
    let path = data_dir("fulltext_malformed_manifest_restart");
    let cassie = seed_index(&path, [("d1".to_string(), "alpha beta".to_string())]);
    replace_artifact(&cassie, *b"FTT1", b"malformed-term-record".to_vec());
    drop(cassie);

    // Act
    let restarted = Cassie::new_with_data_dir(&path).expect("reopen Cassie");
    restarted.startup().expect("reconcile fulltext sidecar");
    let state = restarted
        .midge
        .get_persisted_fulltext_index_state(COLLECTION, INDEX)
        .expect("read reconciled fulltext state")
        .expect("fulltext state");

    // Assert
    assert_eq!(state.total_documents, 1);
    assert_eq!(state.postings["alpha"].len(), 1);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_rebuild_old_fulltext_metadata_during_startup() {
    // Arrange
    let path = data_dir("fulltext_old_metadata_restart");
    let cassie = seed_index(&path, [("d1".to_string(), "alpha beta".to_string())]);
    let (_, mut metadata) = artifacts_with_magic(&cassie, *b"FTM1")
        .into_iter()
        .next()
        .expect("fulltext metadata");
    metadata[4] = 4;
    replace_artifact(&cassie, *b"FTM1", metadata);
    drop(cassie);

    // Act
    let restarted = Cassie::new_with_data_dir(&path).expect("reopen Cassie");
    restarted.startup().expect("upgrade fulltext sidecar");
    let metadata = artifacts_with_magic(&restarted, *b"FTM1")
        .into_iter()
        .next()
        .map(|(_, value)| value)
        .expect("upgraded fulltext metadata");

    // Assert
    assert_eq!(metadata[4], 5, "startup must publish current v5 metadata");
    assert!(restarted
        .midge
        .get_persisted_fulltext_index_state(COLLECTION, INDEX)
        .expect("read upgraded fulltext state")
        .is_some());
    let _ = std::fs::remove_dir_all(path);
}

fn frequent_ranked_rows(matches: usize, budget: usize, query: &str) -> Vec<Vec<Value>> {
    let mut config =
        crate::support_sql::with_test_root_password(cassie::config::CassieRuntimeConfig::default());
    config.limits.query_memory_budget_bytes = budget;
    let cassie = Cassie::new_in_memory_with_config(config).expect("create memory fixture");
    let body = "alpha beta ".repeat(100);
    install_index(
        &cassie,
        (0..matches).map(|index| (format!("match-{index:04}"), body.clone())),
    );
    let session = cassie.create_session("root", None);
    let result = cassie
        .execute_sql(&session, query, vec![])
        .expect("rank the frequent term within the query budget");
    let metrics = &cassie.metrics()["search"];
    assert!(
        metrics["posting_reads_total"].as_u64().unwrap_or_default() > 0,
        "the query must run the persisted ranked path: {metrics}"
    );
    assert_eq!(
        metrics["row_scan_fallback_total"].as_u64(),
        Some(0),
        "the result must not come from an ordinary scan"
    );
    result.rows().to_vec()
}

/// Refs #2046.
#[test]
fn should_rank_a_frequent_term_within_a_fixed_query_budget() {
    // Arrange
    let match_counts = [8, 256];
    let ample_budget = 16 * 1024 * 1024;
    let tight_budget = 256 * 1024;
    let materialized_query =
        "SELECT _id, search_score(body, 'alpha', 'query') AS score FROM fulltext_index_completeness \
         WHERE search(body, 'alpha', 'query') ORDER BY score DESC LIMIT 3";
    let bounded_query =
        "SELECT _id, search_score(body, 'alpha') AS score FROM fulltext_index_completeness \
         WHERE search(body, 'alpha') ORDER BY score DESC LIMIT 3";

    // Act
    let ample =
        match_counts.map(|matches| frequent_ranked_rows(matches, ample_budget, materialized_query));
    let tight =
        match_counts.map(|matches| frequent_ranked_rows(matches, tight_budget, bounded_query));

    // Assert
    assert_eq!(tight, ample);
    for rows in tight {
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows.iter().map(|row| &row[0]).collect::<Vec<_>>(),
            ["match-0000", "match-0001", "match-0002"]
                .map(|id| Value::String(id.to_owned()))
                .iter()
                .collect::<Vec<_>>()
        );
        assert!(rows.iter().all(|row| row[1] == rows[0][1]));
        assert!(matches!(rows[0][1], Value::Float64(score) if score > 0.0));
    }
}

/// Refs #2046.
#[test]
fn should_fallback_when_document_statistics_overstate_their_term_count() {
    // Arrange
    let mut config =
        crate::support_sql::with_test_root_password(cassie::config::CassieRuntimeConfig::default());
    config.limits.execution_result_cache_enabled =
        cassie::config::ExecutionResultCacheEnabled::disabled();
    config.limits.query_memory_budget_bytes = 256 * 1024;
    let cassie = Cassie::new_in_memory_with_config(config).expect("create memory fixture");
    install_index(&cassie, [("d1".to_owned(), "alpha".to_owned())]);
    let query =
        "SELECT _id, search_score(body, 'alpha') AS score FROM fulltext_index_completeness \
                 WHERE search(body, 'alpha') ORDER BY score DESC LIMIT 1";
    let expected = search(&cassie, query);
    let before = fallback_count(&cassie, "invalid_persisted_artifact");
    // One token, a claim of 10,000 terms, and no term entries.
    replace_artifact(&cassie, *b"FTD2", b"FTD2\x01\x90\x4e".to_vec());

    // Act
    let result = search(&cassie, query);

    // Assert
    assert_eq!(result.rows(), expected.rows());
    assert!(fallback_count(&cassie, "invalid_persisted_artifact") > before);
}
