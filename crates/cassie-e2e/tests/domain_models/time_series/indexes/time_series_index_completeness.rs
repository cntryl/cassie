use cassie::app::Cassie;
use cassie::types::Value;
use cassie_storage::adapter::StorageFamily;
use serde_json::{json, Value as JsonValue};

use super::support_sql as support;

const TABLE: &str = "ts_complete_events";
const INDEX: &str = "idx_ts_complete_time";
const QUERY: &str = "SELECT amount FROM ts_complete_events WHERE event_at >= '2026-01-01T00:00:00Z' AND event_at < '2026-01-01T02:00:00Z' ORDER BY amount";

fn fixture(label: &str) -> (Cassie, String) {
    fixture_with_storage(label, false)
}

fn persistent_fixture(label: &str) -> (Cassie, String) {
    fixture_with_storage(label, true)
}

fn fixture_with_storage(label: &str, persistent: bool) -> (Cassie, String) {
    let path = support::data_dir(label);
    let cassie = if persistent {
        Cassie::new_with_data_dir(&path).expect("cassie")
    } else {
        crate::support_sql::new_in_memory_cassie().expect("cassie")
    };
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE ts_complete_events (tenant TEXT, event_at TIMESTAMP, amount INT)",
            vec![],
        )
        .expect("create table");
    cassie
        .execute_sql(
            &session,
            "CREATE INDEX idx_ts_complete_time ON ts_complete_events USING time_series (event_at) WITH (bucket_width = '1 hour', partition_by = tenant)",
            vec![],
        )
        .expect("create index");
    cassie
        .midge
        .put_fresh_time_series_documents(
            &canonical_collection(&cassie),
            vec![
                (
                    Some("event-1".to_string()),
                    json!({"tenant":"acme","event_at":"2026-01-01T00:00:00Z","amount":10}),
                ),
                (
                    Some("event-2".to_string()),
                    json!({"tenant":"acme","event_at":"2026-01-01T00:30:00Z","amount":20}),
                ),
                (
                    Some("event-3".to_string()),
                    json!({"tenant":"acme","event_at":"2026-01-01T01:00:00Z","amount":30}),
                ),
            ],
        )
        .expect("seed documents");
    (cassie, path)
}

fn canonical_collection(cassie: &Cassie) -> String {
    cassie
        .catalog
        .get_schema(TABLE)
        .expect("table metadata")
        .collection
}

fn canonical_index(cassie: &Cassie) -> String {
    cassie
        .catalog
        .get_index(&canonical_collection(cassie), INDEX)
        .expect("index metadata")
        .name
}

fn membership_entries(cassie: &Cassie) -> Vec<(Vec<u8>, Vec<u8>)> {
    let prefix = cassie
        .midge
        .time_series_index_prefix_for_diagnostics(
            &canonical_collection(cassie),
            &canonical_index(cassie),
        )
        .expect("membership prefix");
    cassie
        .midge
        .raw_scan_prefix(StorageFamily::Data, &prefix)
        .expect("membership entries")
}

fn manifest_key(cassie: &Cassie) -> Vec<u8> {
    cassie
        .midge
        .time_series_manifest_key_for_diagnostics(
            &canonical_collection(cassie),
            &canonical_index(cassie),
        )
        .expect("manifest key")
}

fn manifest(cassie: &Cassie) -> JsonValue {
    serde_json::from_slice(
        &cassie
            .midge
            .raw_get(StorageFamily::Data, &manifest_key(cassie))
            .expect("read manifest")
            .expect("manifest exists"),
    )
    .expect("valid manifest")
}

fn bucket_count_entries(cassie: &Cassie) -> Vec<(Vec<u8>, Vec<u8>)> {
    let prefix = cassie
        .midge
        .time_series_bucket_count_prefix_for_diagnostics(
            &canonical_collection(cassie),
            &canonical_index(cassie),
        )
        .expect("bucket count prefix");
    cassie
        .midge
        .raw_scan_prefix(StorageFamily::Data, &prefix)
        .expect("bucket count entries")
}

fn execute_query(cassie: &Cassie) -> cassie_runtime::QueryResult {
    cassie
        .execute_sql(&cassie.create_session("tester", None), QUERY, vec![])
        .expect("time-series query")
}

fn expected_rows() -> Vec<Vec<Value>> {
    vec![
        vec![Value::Int64(10)],
        vec![Value::Int64(20)],
        vec![Value::Int64(30)],
    ]
}

fn assert_fallback(cassie: &Cassie, reason: &str) {
    let metrics = cassie.metrics();
    assert_eq!(metrics["time_series"]["fallback_scans"].as_u64(), Some(1));
    assert_eq!(
        metrics["time_series"]["last_fallback_reason"].as_str(),
        Some(reason)
    );
}

#[test]
fn should_fallback_given_one_missing_membership_among_valid_bucket_entries() {
    // Arrange
    let (cassie, path) = fixture("time-series-one-missing-membership");
    let missing = membership_entries(&cassie)
        .into_iter()
        .find(|(key, _)| key.windows(b"event-2".len()).any(|part| part == b"event-2"))
        .expect("event-2 membership");
    cassie
        .midge
        .raw_delete(StorageFamily::Data, &missing.0)
        .expect("delete one membership");

    // Act
    let result = execute_query(&cassie);

    // Assert
    assert_eq!(result.rows(), expected_rows());
    assert_fallback(&cassie, "incomplete-bucket-membership");
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_fallback_given_dangling_membership_with_surviving_valid_entries() {
    // Arrange
    let (cassie, path) = fixture("time-series-dangling-membership");
    let (key, value) = membership_entries(&cassie)
        .into_iter()
        .find(|(key, _)| key.windows(b"event-2".len()).any(|part| part == b"event-2"))
        .expect("event-2 membership");
    let mut dangling_key = key.clone();
    let offset = dangling_key
        .windows(b"event-2".len())
        .position(|part| part == b"event-2")
        .expect("membership id offset");
    dangling_key[offset..offset + b"ghost-2".len()].copy_from_slice(b"ghost-2");
    cassie
        .midge
        .raw_delete(StorageFamily::Data, &key)
        .expect("delete source membership");
    cassie
        .midge
        .raw_put(StorageFamily::Data, &dangling_key, &value)
        .expect("write dangling membership");

    // Act
    let result = execute_query(&cassie);

    // Assert
    assert_eq!(result.rows(), expected_rows());
    assert_fallback(&cassie, "dangling-bucket-membership");
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_fallback_given_missing_bucket_count_metadata() {
    // Arrange
    let (cassie, path) = fixture("time-series-missing-bucket-count");
    let (key, _) = bucket_count_entries(&cassie)
        .into_iter()
        .next()
        .expect("bucket count");
    cassie
        .midge
        .raw_delete(StorageFamily::Data, &key)
        .expect("delete bucket count");

    // Act
    let result = execute_query(&cassie);

    // Assert
    assert_eq!(result.rows(), expected_rows());
    assert_fallback(&cassie, "missing-bucket-metadata");
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_fallback_given_corrupt_bucket_count() {
    // Arrange
    let (cassie, path) = fixture("time-series-corrupt-bucket-count");
    let (key, _) = bucket_count_entries(&cassie)
        .into_iter()
        .next()
        .expect("bucket count");
    cassie
        .midge
        .raw_put(StorageFamily::Data, &key, b"corrupt")
        .expect("corrupt bucket count");

    // Act
    let result = execute_query(&cassie);

    // Assert
    assert_eq!(result.rows(), expected_rows());
    assert_fallback(&cassie, "corrupt-bucket-metadata");
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

/// Refs #2079. A range checks the buckets that it reads. The total over all
/// buckets is checked at startup.
#[test]
fn should_rebuild_a_corrupt_manifest_total_during_restart() {
    // Arrange
    let (cassie, path) = persistent_fixture("time-series-corrupt-total");
    let expected = manifest(&cassie)["total_membership"].clone();
    let mut corrupted = manifest(&cassie);
    corrupted["total_membership"] = json!(99);
    cassie
        .midge
        .raw_put(
            StorageFamily::Data,
            &manifest_key(&cassie),
            &serde_json::to_vec(&corrupted).expect("encode corrupt manifest"),
        )
        .expect("corrupt manifest total");
    let before = execute_query(&cassie);
    drop(cassie);

    // Act
    let reopened = Cassie::new_with_data_dir(&path).expect("reopen cassie");
    reopened.startup().expect("repair during restart");
    let after = execute_query(&reopened);

    // Assert
    assert_eq!(before.rows(), expected_rows());
    assert_eq!(after.rows(), expected_rows());
    assert_eq!(manifest(&reopened)["total_membership"], expected);
    drop(reopened);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_fallback_given_stale_manifest_generation() {
    // Arrange
    let (cassie, path) = fixture("time-series-stale-generation");
    let mut corrupted = manifest(&cassie);
    corrupted["generation"] = json!(0);
    cassie
        .midge
        .raw_put(
            StorageFamily::Data,
            &manifest_key(&cassie),
            &serde_json::to_vec(&corrupted).expect("encode stale manifest"),
        )
        .expect("stale manifest generation");

    // Act
    let result = execute_query(&cassie);

    // Assert
    assert_eq!(result.rows(), expected_rows());
    assert_fallback(&cassie, "stale-bucket-metadata");
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_rebuild_missing_manifest_during_restart() {
    // Arrange
    let (cassie, path) = persistent_fixture("time-series-restart-missing-manifest");
    cassie
        .midge
        .raw_delete(StorageFamily::Data, &manifest_key(&cassie))
        .expect("delete manifest");
    drop(cassie);

    // Act
    let restarted = Cassie::new_with_data_dir(&path).expect("restarted cassie");
    restarted.startup().expect("restart reconciliation");
    let result = execute_query(&restarted);

    // Assert
    assert_eq!(result.rows(), expected_rows());
    assert_eq!(manifest(&restarted)["version"].as_u64(), Some(1));
    assert_eq!(
        restarted.metrics()["time_series"]["bucket_native_hits"].as_u64(),
        Some(1)
    );
    drop(restarted);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_rebuild_old_manifest_version_during_restart() {
    // Arrange
    let (cassie, path) = persistent_fixture("time-series-restart-old-manifest");
    let mut old = manifest(&cassie);
    old["version"] = json!(0);
    cassie
        .midge
        .raw_put(
            StorageFamily::Data,
            &manifest_key(&cassie),
            &serde_json::to_vec(&old).expect("encode old manifest"),
        )
        .expect("write old manifest");
    drop(cassie);

    // Act
    let restarted = Cassie::new_with_data_dir(&path).expect("restarted cassie");
    restarted.startup().expect("restart reconciliation");
    let result = execute_query(&restarted);

    // Assert
    assert_eq!(result.rows(), expected_rows());
    assert_eq!(manifest(&restarted)["version"].as_u64(), Some(1));
    assert_eq!(
        restarted.metrics()["time_series"]["bucket_native_hits"].as_u64(),
        Some(1)
    );
    drop(restarted);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_maintain_exact_metadata_after_bulk_update() {
    // Arrange
    let (cassie, path) = fixture("time-series-lifecycle-metadata");
    let session = cassie.create_session("tester", None);

    // Act
    cassie
        .execute_sql(
            &session,
            "UPDATE ts_complete_events SET event_at = '2026-01-01T01:30:00Z' WHERE amount = 20",
            vec![],
        )
        .expect("update bucket membership");
    let metadata = manifest(&cassie);
    let counts = bucket_count_entries(&cassie);

    // Assert
    assert_eq!(metadata["version"].as_u64(), Some(1));
    assert_eq!(metadata["total_membership"].as_u64(), Some(3));
    assert_eq!(
        metadata["generation"].as_u64(),
        Some(
            cassie
                .midge
                .collection_generation(&canonical_collection(&cassie))
                .expect("collection generation")
        )
    );
    assert_eq!(counts.len(), 2);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_maintain_exact_metadata_after_bulk_delete() {
    // Arrange
    let (cassie, path) = fixture("time-series-lifecycle-delete-metadata");
    let session = cassie.create_session("tester", None);

    // Act
    cassie
        .execute_sql(
            &session,
            "DELETE FROM ts_complete_events WHERE amount = 30",
            vec![],
        )
        .expect("delete bucket membership");
    let metadata = manifest(&cassie);
    let counts = bucket_count_entries(&cassie);

    // Assert
    assert_eq!(metadata["version"].as_u64(), Some(1));
    assert_eq!(metadata["total_membership"].as_u64(), Some(2));
    assert_eq!(
        metadata["generation"].as_u64(),
        Some(
            cassie
                .midge
                .collection_generation(&canonical_collection(&cassie))
                .expect("collection generation")
        )
    );
    assert_eq!(counts.len(), 1);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_check_healthy_time_series_membership_with_bounded_restart_scratch() {
    // Arrange
    use cassie_core::request::{Interruption, RequestCancellation, RequestMemory};
    let (cassie, path) = fixture("time-series-bounded-restart-scratch");
    let collection = canonical_collection(&cassie);
    for batch in 0..8 {
        let rows = (0..8)
            .map(|row| {
                let partition = format!("batch-{batch}-row-{row}");
                (
                    Some(partition.clone()),
                    json!({
                        "tenant": partition,
                        "amount": row,
                        "event_at": "2026-01-01T01:30:00Z"
                    }),
                )
            })
            .collect();
        cassie
            .midge
            .put_fresh_time_series_documents(&collection, rows)
            .expect("seed small additional bucket batch");
    }
    let original_manifest = manifest(&cassie);
    let original_sequence = cassie
        .midge
        .native_memory_diagnostics()
        .expect("sequence before healthy restart verification")
        .runtime
        .current_sequence;
    let cancellation = RequestCancellation::new();
    let interruption = Interruption::new(None, &cancellation);
    let tiny = RequestMemory::new(1);
    let bounded = RequestMemory::new(16 * 1024);

    // Act
    let refused = cassie.midge.reconcile_time_series_indexes(
        &cassie_storage::adapter::StorageRequestContext::new(None, interruption, &tiny),
    );
    cassie
        .midge
        .reconcile_time_series_indexes(&cassie_storage::adapter::StorageRequestContext::new(
            None,
            interruption,
            &bounded,
        ))
        .expect("streaming restart verification");

    // Assert
    assert!(refused
        .expect_err("tiny budget must refuse")
        .to_string()
        .contains("memory"));
    assert_eq!(tiny.current_bytes(), 0);
    assert!(bounded.peak_bytes() > 0);
    assert_eq!(bounded.current_bytes(), 0);
    assert_eq!(manifest(&cassie), original_manifest);
    assert_eq!(membership_entries(&cassie).len(), 67);
    assert_eq!(
        cassie
            .midge
            .native_memory_diagnostics()
            .expect("sequence after healthy restart verification")
            .runtime
            .current_sequence,
        original_sequence,
        "healthy verification must not repair the index"
    );
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_leave_time_series_membership_intact_after_refused_startup_repair() {
    // Arrange
    use cassie_core::request::{Interruption, RequestCancellation, RequestMemory};
    let (cassie, path) = fixture("time-series-refused-repair");
    let original = membership_entries(&cassie);
    cassie
        .midge
        .raw_delete(StorageFamily::Data, &manifest_key(&cassie))
        .expect("remove manifest");
    let cancel = RequestCancellation::new();
    let memory = RequestMemory::new(1);
    let controls = cassie_storage::adapter::StorageRequestContext::new(
        None,
        Interruption::new(None, &cancel),
        &memory,
    );

    // Act
    let refused = cassie.midge.reconcile_time_series_indexes(&controls);

    // Assert
    assert!(refused
        .expect_err("repair must refuse tiny budget")
        .to_string()
        .contains("memory"));
    assert_eq!(membership_entries(&cassie), original);
    assert_eq!(memory.current_bytes(), 0);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_preserve_time_series_artifacts_when_repair_is_canceled_during_source_scan() {
    // Arrange
    use cassie_core::request::{Interruption, RequestCancellation, RequestMemory};
    use cassie_runtime::controls::scan_control::current_query_scan_control_scope;
    use cassie_runtime::controls::scan_control::query_scan_control_test_guard;
    use cassie_runtime::controls::scan_control::set_query_scan_cancellation_after_entries;
    use cassie_storage::adapter::StorageError;
    use cassie_storage::adapter::StorageRequestContext;

    let (cassie, path) = fixture("time-series-canceled-repair");
    let original_memberships = membership_entries(&cassie);
    let original_counts = bucket_count_entries(&cassie);
    let key = manifest_key(&cassie);
    cassie
        .midge
        .raw_delete(StorageFamily::Data, &key)
        .expect("remove manifest");
    let guard = query_scan_control_test_guard();
    set_query_scan_cancellation_after_entries(Some(2));
    let scope = current_query_scan_control_scope().expect("request-local scan scope");
    let cancel = RequestCancellation::new();
    let memory = RequestMemory::new(16 * 1024);
    let controls = StorageRequestContext::new(None, Interruption::new(None, &cancel), &memory)
        .with_scan_control(Some(&scope));

    // Act
    let canceled = cassie.midge.reconcile_time_series_indexes(&controls);

    // Assert
    assert!(matches!(canceled, Err(StorageError::QueryCanceled)));
    assert!(memory.peak_bytes() > 0);
    assert_eq!(memory.current_bytes(), 0);
    assert_eq!(membership_entries(&cassie), original_memberships);
    assert_eq!(bucket_count_entries(&cassie), original_counts);
    assert!(cassie
        .midge
        .raw_get(StorageFamily::Data, &key)
        .expect("read interrupted manifest")
        .is_none());

    drop(guard);
    cassie
        .midge
        .reconcile_time_series_indexes(&StorageRequestContext::new(
            None,
            Interruption::new(None, &cancel),
            &memory,
        ))
        .expect("finish repair with a fresh scan");
    assert_eq!(execute_query(&cassie).rows(), expected_rows());
    assert_eq!(manifest(&cassie)["total_membership"].as_u64(), Some(3));
    assert_eq!(memory.current_bytes(), 0);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_keep_the_duplicate_membership_diagnostic_during_time_series_restart() {
    // Arrange
    use cassie_core::request::{Interruption, RequestCancellation, RequestMemory};
    use cassie_storage::adapter::StorageError;
    use cassie_storage::adapter::StorageRequestContext;

    let (cassie, path) = fixture("time-series-duplicate-restart-membership");
    let (key, raw) = membership_entries(&cassie)
        .into_iter()
        .find(|(key, _)| key.windows(b"event-3".len()).any(|part| part == b"event-3"))
        .expect("source membership in second bucket");
    let mut duplicate = key.clone();
    let id_offset = duplicate
        .windows(b"event-3".len())
        .position(|part| part == b"event-3")
        .expect("source member ID");
    duplicate[id_offset..id_offset + b"event-1".len()].copy_from_slice(b"event-1");
    cassie
        .midge
        .raw_delete(StorageFamily::Data, &key)
        .expect("replace second bucket membership");
    cassie
        .midge
        .raw_put(StorageFamily::Data, &duplicate, &raw)
        .expect("add the first bucket's member ID to the second bucket");
    let persisted = membership_entries(&cassie);
    let cancel = RequestCancellation::new();
    let memory = RequestMemory::new(16 * 1024);
    let controls = StorageRequestContext::new(None, Interruption::new(None, &cancel), &memory);

    // Act
    let refused = cassie.midge.reconcile_time_series_indexes(&controls);

    // Assert
    assert!(matches!(
        refused,
        Err(StorageError::Parse(message)) if message == "duplicate time-series membership id"
    ));
    assert_eq!(membership_entries(&cassie), persisted);
    assert_eq!(memory.current_bytes(), 0);
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}
