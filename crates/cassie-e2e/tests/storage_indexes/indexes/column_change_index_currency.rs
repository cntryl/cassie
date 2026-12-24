//! A column change that touches no indexed value leaves every index current,
//! and a startup repair that does not fit the query memory budget leaves its
//! index unused instead of stopping the server (#2029).

use cassie::app::{Cassie, CassieSession};
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;
use cassie_storage::adapter::StorageFamily;

use super::support_sql as support;

/// Too small to repair either index of the seeded tables, large enough to
/// start, to verify healthy indexes and to write a row.
const SMALL_BUDGET: usize = 224 * 1024;
const ROWS: u32 = 400;
const IN_RANGE: &str = "SELECT count(*) FROM readings \
    WHERE event_at >= '2026-01-01T01:00:00Z' AND event_at < '2026-01-01T02:00:00Z' \
    AND tenant = 't1'";
const LATE_ROW: &str = "INSERT INTO readings (id, tenant, event_at) \
    VALUES (1000, 't1', '2026-01-01T01:00:30Z')";

fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
    cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("statement failed: {sql}: {error}"))
        .rows()
        .to_vec()
}

fn run_all(cassie: &Cassie, session: &CassieSession, statements: &[&str]) {
    for sql in statements {
        let _ = run(cassie, session, sql);
    }
}

fn memory_instance() -> (Cassie, CassieSession) {
    let cassie = support::new_in_memory_cassie().expect("memory instance");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    seed(&cassie, &session);
    (cassie, session)
}

fn open(path: &str, budget: Option<usize>) -> (Cassie, CassieSession) {
    let mut config =
        support::with_test_root_password(CassieRuntimeConfig::from_env().expect("config"));
    if let Some(budget) = budget {
        config.limits.query_memory_budget_bytes = budget;
    }
    let cassie = Cassie::new_local_with_data_dir_and_config(path, config).expect("open Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    (cassie, session)
}

/// One table for each kind of index that records the generation it was built at.
fn seed(cassie: &Cassie, session: &CassieSession) {
    support::install_vector_extension(cassie);
    let readings = format!(
        "INSERT INTO readings (id, tenant, event_at) \
         SELECT i, 't' || (i % 3), TIMESTAMP '2026-01-01 00:00:00' + (i || ' minutes')::interval \
         FROM generate_series(1, {ROWS}) AS g(i)"
    );
    let vectors = |table: &str| {
        format!(
            "INSERT INTO {table} (id, embedding) \
             SELECT i, ('[1,2,3,4,5,6,7,' || (i % 9) || ']')::vector \
             FROM generate_series(1, {ROWS}) AS g(i)"
        )
    };
    run_all(
        cassie,
        session,
        &[
            "CREATE TABLE readings (id INT PRIMARY KEY, tenant TEXT, event_at TIMESTAMP, spare TEXT)",
            &readings,
            "CREATE INDEX readings_ts ON readings USING time_series (event_at) \
             WITH (bucket_width = '1 hour', partition_by = tenant)",
            "CREATE TABLE docs (id INT PRIMARY KEY, body TEXT, spare TEXT)",
            "INSERT INTO docs (id, body) VALUES (1, 'alpha beta'), (2, 'gamma')",
            "CREATE INDEX docs_body ON docs USING fulltext (body)",
            "CREATE TABLE vecs (id INT PRIMARY KEY, embedding VECTOR(8), spare TEXT)",
            &vectors("vecs"),
            "CREATE INDEX vecs_ivf ON vecs USING ivfflat (embedding vector_l2_ops) WITH (lists = 2)",
            "CREATE TABLE nodes (id INT PRIMARY KEY, embedding VECTOR(8), spare TEXT)",
            &vectors("nodes"),
            "CREATE INDEX nodes_hnsw ON nodes USING hnsw (embedding vector_l2_ops)",
        ],
    );
}

fn collection(cassie: &Cassie, table: &str) -> String {
    support::canonical_test_collection(cassie, table)
}

fn generation(cassie: &Cassie, table: &str) -> u64 {
    cassie
        .midge
        .collection_generation(&collection(cassie, table))
        .expect("table generation")
}

fn manifest_key(cassie: &Cassie) -> Vec<u8> {
    cassie
        .midge
        .time_series_manifest_key_for_diagnostics(
            &collection(cassie, "readings"),
            &support::canonical_test_index(cassie, "readings", "readings_ts"),
        )
        .expect("manifest key")
}

fn manifest(cassie: &Cassie) -> serde_json::Value {
    let raw = cassie
        .midge
        .raw_get(StorageFamily::Data, &manifest_key(cassie))
        .expect("read manifest")
        .expect("manifest");
    serde_json::from_slice(&raw).expect("manifest JSON")
}

fn time_series_is_current(cassie: &Cassie) -> bool {
    manifest(cassie)["generation"].as_u64() == Some(generation(cassie, "readings"))
}

fn vector_is_current(cassie: &Cassie, table: &str) -> bool {
    cassie
        .midge
        .get_vector_index_state(&collection(cassie, table), "embedding")
        .expect("vector state")
        .is_some()
}

fn stale_indexes(cassie: &Cassie) -> Vec<&'static str> {
    let fulltext = cassie
        .midge
        .get_persisted_fulltext_index_state(
            &collection(cassie, "docs"),
            &support::canonical_test_index(cassie, "docs", "docs_body"),
        )
        .expect("full-text state")
        .map(|state| state.built_generation);
    [
        ("time_series", time_series_is_current(cassie)),
        ("fulltext", fulltext == Some(generation(cassie, "docs"))),
        ("ivfflat", vector_is_current(cassie, "vecs")),
        ("hnsw", vector_is_current(cassie, "nodes")),
    ]
    .into_iter()
    .filter_map(|(kind, current)| (!current).then_some(kind))
    .collect()
}

/// Searches both vector tables and returns how many searches left their index.
fn vector_fallbacks(cassie: &Cassie, session: &CassieSession) -> u64 {
    let fallbacks = || {
        let metrics = cassie.metrics();
        ["ivfflat_fallbacks", "hnsw_fallbacks"]
            .iter()
            .map(|name| metrics["vector"][name].as_u64().unwrap_or_default())
            .sum::<u64>()
    };
    let before = fallbacks();
    for table in ["vecs", "nodes"] {
        let _ = run(
            cassie,
            session,
            &format!(
                "SELECT id, vector_distance(embedding, '[1,2,3,4,5,6,7,8]') AS distance \
                 FROM {table} ORDER BY distance ASC LIMIT 1"
            ),
        );
    }
    fallbacks() - before
}

#[test]
fn should_keep_every_index_current_after_a_column_is_added() {
    // Arrange
    let (cassie, session) = memory_instance();

    // Act
    run_all(
        &cassie,
        &session,
        &[
            "ALTER TABLE readings ADD COLUMN note TEXT",
            "ALTER TABLE docs ADD COLUMN note TEXT",
            "ALTER TABLE vecs ADD COLUMN note TEXT",
            "ALTER TABLE nodes ADD COLUMN note TEXT",
        ],
    );

    // Assert
    assert_eq!(stale_indexes(&cassie), Vec::<&str>::new());
    assert_eq!(vector_fallbacks(&cassie, &session), 0);
}

#[test]
fn should_keep_every_index_current_after_an_unindexed_column_is_dropped() {
    // Arrange
    let (cassie, session) = memory_instance();

    // Act
    run_all(
        &cassie,
        &session,
        &[
            "ALTER TABLE readings DROP COLUMN spare",
            "ALTER TABLE docs DROP COLUMN spare",
            "ALTER TABLE vecs DROP COLUMN spare",
            "ALTER TABLE nodes DROP COLUMN spare",
        ],
    );

    // Assert
    assert_eq!(stale_indexes(&cassie), Vec::<&str>::new());
    assert_eq!(vector_fallbacks(&cassie, &session), 0);
}

#[test]
fn should_keep_every_index_current_after_an_unindexed_column_is_renamed() {
    // Arrange
    let (cassie, session) = memory_instance();

    // Act
    run_all(
        &cassie,
        &session,
        &[
            "ALTER TABLE readings RENAME COLUMN spare TO kept",
            "ALTER TABLE docs RENAME COLUMN spare TO kept",
            "ALTER TABLE vecs RENAME COLUMN spare TO kept",
            "ALTER TABLE nodes RENAME COLUMN spare TO kept",
        ],
    );

    // Assert
    assert_eq!(stale_indexes(&cassie), Vec::<&str>::new());
    assert_eq!(vector_fallbacks(&cassie, &session), 0);
}

#[test]
fn should_index_a_row_written_in_the_transaction_that_adds_a_column() {
    // Arrange
    let (cassie, session) = memory_instance();

    // Act
    run_all(
        &cassie,
        &session,
        &[
            "BEGIN",
            "ALTER TABLE readings ADD COLUMN note TEXT",
            LATE_ROW,
            "COMMIT",
        ],
    );

    // Assert
    assert!(time_series_is_current(&cassie));
    assert_eq!(
        run(&cassie, &session, IN_RANGE),
        vec![vec![Value::Int64(21)]]
    );
}

#[test]
fn should_restart_after_adding_a_column_given_a_small_query_budget() {
    // Arrange
    let path = support::data_dir("add-column-small-budget-restart");
    let (cassie, session) = open(&path, None);
    seed(&cassie, &session);
    run_all(
        &cassie,
        &session,
        &[
            "ALTER TABLE readings ADD COLUMN note TEXT",
            "ALTER TABLE vecs ADD COLUMN note TEXT",
        ],
    );
    drop(session);
    drop(cassie);

    // Act
    let (cassie, _session) = open(&path, Some(SMALL_BUDGET));

    // Assert
    assert_eq!(stale_indexes(&cassie), Vec::<&str>::new());
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

/// An earlier version raised the generation without stamping the index.
fn leave_time_series_index_behind(cassie: &Cassie) {
    let mut behind = manifest(cassie);
    behind["generation"] = serde_json::json!(generation(cassie, "readings") - 1);
    cassie
        .midge
        .raw_put(
            StorageFamily::Data,
            &manifest_key(cassie),
            &serde_json::to_vec(&behind).expect("manifest bytes"),
        )
        .expect("leave the time-series index behind");
}

#[test]
fn should_start_with_indexes_left_unused_when_their_repair_does_not_fit() {
    // Arrange
    let path = support::data_dir("unrepairable-index-restart");
    let (cassie, session) = open(&path, None);
    seed(&cassie, &session);
    leave_time_series_index_behind(&cassie);
    let state = cassie
        .midge
        .vector_state_key_for_diagnostics(&collection(&cassie, "vecs"), "embedding")
        .expect("vector state key");
    cassie
        .midge
        .raw_delete(StorageFamily::Data, &state)
        .expect("remove the IVFFlat state");
    drop(session);
    drop(cassie);

    // Act
    let (cassie, session) = open(&path, Some(SMALL_BUDGET));
    let reported = run(
        &cassie,
        &session,
        "SELECT artifact FROM pg_catalog.pg_maintenance_debt ORDER BY artifact",
    );
    let _ = run(&cassie, &session, LATE_ROW);
    let used_after_write = time_series_is_current(&cassie);
    let counted = run(&cassie, &session, "SELECT count(*) FROM readings");
    let ivfflat_current = vector_is_current(&cassie, "vecs");
    drop(session);
    drop(cassie);
    let (repaired, session) = open(&path, None);
    let in_range = run(&repaired, &session, IN_RANGE);

    // Assert
    let reported = format!("{reported:?}");
    assert!(reported.contains("readings_ts"), "{reported}");
    assert!(reported.contains("embedding"), "{reported}");
    assert!(!used_after_write, "a write must not revive the index");
    assert!(!ivfflat_current);
    assert_eq!(counted, vec![vec![Value::Int64(i64::from(ROWS) + 1)]]);
    assert_eq!(in_range, vec![vec![Value::Int64(21)]]);
    assert_eq!(stale_indexes(&repaired), Vec::<&str>::new());
    drop(repaired);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_leave_an_index_unused_when_it_cannot_be_checked() {
    // Arrange
    let path = support::data_dir("unchecked-index-restart");
    let (cassie, session) = open(&path, None);
    seed(&cassie, &session);
    // The check holds one key at a time, and this key outgrows the small budget.
    let _ = run(
        &cassie,
        &session,
        "INSERT INTO readings (id, tenant, event_at) \
         VALUES (999, repeat('x', 40000), '2026-01-01T01:00:00Z')",
    );
    drop(session);
    drop(cassie);

    // Act
    let (cassie, session) = open(&path, Some(SMALL_BUDGET));
    let reported = run(
        &cassie,
        &session,
        "SELECT artifact FROM pg_catalog.pg_maintenance_debt ORDER BY artifact",
    );
    let used = time_series_is_current(&cassie);

    // Assert
    let reported = format!("{reported:?}");
    assert!(reported.contains("readings_ts"), "{reported}");
    assert!(!used, "an unchecked index must not answer queries");
    drop(session);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_forget_a_refused_repair_with_its_dropped_index() {
    // Arrange
    let path = support::data_dir("dropped-unrepaired-index");
    let (cassie, session) = open(&path, None);
    seed(&cassie, &session);
    leave_time_series_index_behind(&cassie);
    drop(session);
    drop(cassie);
    let (cassie, session) = open(&path, Some(SMALL_BUDGET));

    // Act
    run_all(&cassie, &session, &["DROP INDEX readings_ts"]);
    let reported = run(
        &cassie,
        &session,
        "SELECT artifact FROM pg_catalog.pg_maintenance_debt ORDER BY artifact",
    );

    // Assert
    let reported = format!("{reported:?}");
    assert!(!reported.contains("readings_ts"), "{reported}");
    drop(session);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}
