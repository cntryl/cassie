//! #1674. Real loopback Sqrzl provider, distinct from the filesystem simulator.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use cntryl_midge::{CloudObjectLayout, DurabilityFrontiersSnapshot};
use cntryl_midge_core::OperationDeadline;
use cntryl_midge_storage::cloud::{BlockingCloud, CloudStorage};
use cntryl_midge_storage::providers::build_cloud_storage_with_timeout;
use cntryl_midge_storage::test_support::sqrzl::ensure_sqrzl_s3_bucket_at;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::ordered_scratch_fixture::{
    assert_sorted_rows, durable_state, seed_durable_row, wait_for_opening_publications,
    write_sort_rows, ScratchDirectory, HANG_GUARD, ROWS, SORT_LIMITS,
};
use super::scratch_transport::{Attempt, Capture};
use super::storage_config::{open_config_from, StorageConfig, WritePolicy};
use super::{Midge, StorageError};

const ENDPOINT: &str = "http://127.0.0.1:9000";
const COLLECTION: &str = "cloud_scratch_source";
const ROW_ID: &str = "durable";
const MAX_OBJECT_BYTES: u64 = 16 * 1024 * 1024;
const TAG: u8 = 0x4a;

struct Namespace {
    endpoint: String,
    bucket: String,
    prefix: String,
}

impl Namespace {
    fn config(&self, directory: &ScratchDirectory) -> StorageConfig {
        let read = |key: &str| match key {
            "CASSIE_STORAGE_MODE" => Some("cloud".to_owned()),
            "CASSIE_STORAGE_PROVIDER" => Some("sqrzl-s3".to_owned()),
            "CASSIE_STORAGE_ENDPOINT" => Some(self.endpoint.clone()),
            "CASSIE_STORAGE_BUCKET" => Some(self.bucket.clone()),
            "CASSIE_STORAGE_PREFIX" => Some(self.prefix.clone()),
            "CASSIE_STORAGE_CACHE_PATH" => {
                Some(directory.0.to_str().expect("UTF-8 cache").to_owned())
            }
            _ => None,
        };
        open_config_from(&directory.0, &read).expect("resolve Cassie cloud storage")
    }

    fn open(&self, directory: &ScratchDirectory) -> Midge {
        let config = self.config(directory);
        assert_eq!(config.write_policy, WritePolicy::CloudBackground);
        assert!(config.writer_handoff.is_none());
        let store = Midge::open_with_write_policy(
            config.open_options,
            "postgres",
            config.write_policy,
            false,
        )
        .expect("open the real Cassie Sqrzl adapter");
        store
            .ensure_families_ready()
            .expect("initialize Cassie families");
        assert!(!store.cloud_writer_unavailable());
        assert!(matches!(
            store.open_local_ordered_scratch(SORT_LIMITS),
            Err(StorageError::Unsupported(_))
        ));
        store
    }

    fn snapshot(
        &self,
        provider: &CloudStorage,
        capture: &Capture,
        phase: &str,
    ) -> BTreeMap<String, String> {
        let deadline = OperationDeadline::from_budget(HANG_GUARD);
        let audit = BlockingCloud::new(provider, &deadline);
        let mut objects = BTreeMap::new();
        for key in audit.list("").expect("list the isolated Sqrzl bucket") {
            let relative = key
                .strip_prefix(&self.prefix)
                .and_then(|key| key.strip_prefix('/'))
                .expect("object in the isolated prefix");
            let bytes = audit
                .get_bounded(&key, MAX_OBJECT_BYTES)
                .expect("read exact provider object")
                .expect("listed object still present");
            let mut digest = String::with_capacity(64);
            for byte in Sha256::digest(&bytes) {
                write!(digest, "{byte:02x}").expect("format digest");
            }
            assert!(objects.insert(relative.to_owned(), digest).is_none());
        }
        let requests = capture.take();
        assert!(
            !requests.is_empty(),
            "missing real provider request evidence"
        );
        assert!(
            requests.iter().all(Attempt::is_successful_read),
            "unexpected inventory traffic"
        );
        println!(
            "{}",
            json!({"phase":phase, "objects":objects, "requests":requests})
        );
        objects
    }
}

fn drain_publication(store: &Midge) -> u64 {
    let metrics = store.engine.metrics();
    let sequence = durable_state(store).0.current_sequence;
    assert!(store
        .engine
        .wait_cloud_durable(sequence, HANG_GUARD)
        .expect("wait for cloud durability"));
    let deadline = Instant::now() + HANG_GUARD;
    while metrics.get_pending_cloud_uploads() != 0 {
        assert!(Instant::now() < deadline, "cloud uploads failed to drain");
        std::thread::park_timeout(Duration::from_millis(2));
    }
    sequence
}

#[derive(Debug, PartialEq, Eq)]
struct Publication {
    frontiers: DurabilityFrontiersSnapshot,
    wal_appends: u64,
    wal_bytes: u64,
    metadata_publications: u64,
}

fn observe(store: &Midge, directory: &ScratchDirectory, phase: &str) -> Publication {
    let metrics = store.engine.metrics();
    let runtime = metrics
        .get_runtime_metrics_with_timeout(HANG_GUARD)
        .expect("read live storage counters");
    let usage = runtime.local_storage.expect("cloud cache ledger").usage;
    let runs = directory.live_run_bytes();
    let run_bytes = runs.values().sum::<u64>();
    let publication = Publication {
        frontiers: metrics.get_durability_frontiers(),
        wal_appends: runtime.wal_append_count,
        wal_bytes: usage.wal_bytes,
        metadata_publications: runtime.latency.cloud_metadata_mirror.count,
    };
    println!(
        "{}",
        json!({
            "phase":phase,
            "owners":runs.len(),
            "file_bytes":run_bytes,
            "ledger":usage,
            "wal_appends":publication.wal_appends,
            "current_sequence":publication.frontiers.current_sequence,
            "wal_local_durable_seq":publication.frontiers.wal_local_durable_seq,
            "wal_cloud_durable_seq":publication.frontiers.wal_cloud_durable_seq,
            "metadata_publications":publication.metadata_publications,
            "pending_uploads":runtime.pending_cloud_uploads,
        })
    );
    assert!(!store.cloud_writer_unavailable());
    assert_eq!(runtime.pending_cloud_uploads, 0);
    assert_eq!(usage.transaction_spill_bytes, run_bytes);
    if phase == "live" {
        assert_eq!(runs.len(), 1);
        assert!((1..=SORT_LIMITS.disk_bytes).contains(&run_bytes));
    } else {
        assert!(runs.is_empty());
    }
    publication
}

fn assert_unchanged(before: &BTreeMap<String, String>, after: &BTreeMap<String, String>) {
    let lease = CloudObjectLayout::LEASE_OBJECT_KEY;
    assert_eq!(
        before.get(lease),
        after.get(lease),
        "lease changed during sampling"
    );
    assert_eq!(before, after, "provider objects changed");
}

fn assert_recovered(namespace: &Namespace, capture: &Capture, payload: &serde_json::Value) {
    let fresh = ScratchDirectory::new();
    let mut reopened = namespace.open(&fresh);
    let rows = reopened
        .scan_documents(COLLECTION)
        .expect("recover from the provider");
    assert!(fresh.live_run_bytes().is_empty());
    reopened
        .engine
        .shutdown(HANG_GUARD)
        .expect("close restored writer");
    let recovery = capture.take();
    println!(
        "{}",
        json!({"phase":"restore", "requests":recovery, "rows":rows.len()})
    );
    assert!(
        recovery.iter().any(Attempt::is_successful_read),
        "fresh recovery did not read from the provider"
    );
    let [row] = rows.as_slice() else {
        panic!("expected one durable row")
    };
    assert_eq!(row.id, ROW_ID);
    assert_eq!(&row.payload, payload);
}

/// Exercise only native scratch over an isolated, real loopback Sqrzl namespace.
///
/// # Panics
/// Fails if provider setup, durability, ordering, isolation, cleanup or recovery
/// cannot be verified. Run only in the dedicated example process.
pub fn run_sqrzl_scratch_probe() {
    // Arrange
    let capture = Capture::default();
    tracing::subscriber::set_global_default(capture.clone()).expect("isolated transport recorder");
    let namespace = Namespace {
        endpoint: std::env::var("CASSIE_STORAGE_ENDPOINT").unwrap_or_else(|_| ENDPOINT.to_owned()),
        bucket: format!("cassie-scratch-{}", uuid::Uuid::new_v4().simple()),
        prefix: format!("probe-{}", uuid::Uuid::new_v4().simple()),
    };
    println!(
        "{}",
        json!({"provider":"sqrzl-s3", "bucket":namespace.bucket,
        "prefix":namespace.prefix, "rows":ROWS, "memory_bytes":SORT_LIMITS.memory_bytes,
        "disk_bytes":SORT_LIMITS.disk_bytes})
    );
    let directory = ScratchDirectory::new();
    // Validate the loopback endpoint through Cassie's real configuration before
    // the Midge fixture signs a bucket request.
    let config = namespace.config(&directory);
    ensure_sqrzl_s3_bucket_at(&namespace.bucket, &namespace.endpoint)
        .expect("create disposable loopback bucket");
    let location = config
        .open_options
        .cloud_storage_topology()
        .expect("cloud topology")
        .control();
    assert_eq!(location.prefix(), namespace.prefix);
    let provider = build_cloud_storage_with_timeout(location.provider(), "", HANG_GUARD)
        .expect("build read-only inventory client from the same Midge provider config");
    assert!(namespace
        .snapshot(&provider, &capture, "empty_bucket")
        .is_empty());
    let mut seeded = namespace.open(&directory);
    let payload = json!({"value":"durable Sqrzl row"});
    seed_durable_row(&seeded, COLLECTION, ROW_ID, payload.clone());
    let seed_sequence = drain_publication(&seeded);
    seeded
        .engine
        .shutdown(HANG_GUARD)
        .expect("close seeded writer");
    drop(seeded);
    let seed_requests = capture.take();
    assert!(
        seed_requests.iter().any(Attempt::is_successful_write),
        "no provider write observed"
    );
    println!(
        "{}",
        json!({"phase":"seed", "sequence":seed_sequence, "requests":seed_requests})
    );

    let mut store = namespace.open(&directory);
    assert!(drain_publication(&store) >= seed_sequence);
    wait_for_opening_publications(&store);
    let before = observe(&store, &directory, "before");
    println!("{}", json!({"phase":"open", "requests":capture.take()}));
    let objects = namespace.snapshot(&provider, &capture, "before_inventory");

    // Act
    let mut writer = store
        .engine
        .open_ordered_scratch(SORT_LIMITS)
        .expect("native scratch");
    write_sort_rows(&mut writer, TAG);
    let live = observe(&store, &directory, "live");
    let staging = capture.take();
    let during = namespace.snapshot(&provider, &capture, "live_inventory");
    assert_sorted_rows(writer.finish().expect("finish native sort"), TAG);
    let retired = observe(&store, &directory, "retired");
    let draining = capture.take();
    let after = namespace.snapshot(&provider, &capture, "retired_inventory");
    store
        .engine
        .shutdown(HANG_GUARD)
        .expect("close scratch writer");
    drop(store);
    drop(directory);
    println!("{}", json!({"phase":"close", "requests":capture.take()}));

    assert_recovered(&namespace, &capture, &payload);

    // Assert
    assert!(objects.contains_key(CloudObjectLayout::LEASE_OBJECT_KEY));
    assert!(objects
        .keys()
        .any(|key| key.starts_with(CloudObjectLayout::SST_PREFIX)
            || (key.starts_with(CloudObjectLayout::WAL_PREFIX)
                && Path::new(key).extension() == Some(OsStr::new("wal")))));
    assert_unchanged(&objects, &during);
    assert_unchanged(&objects, &after);
    assert_eq!(before, live);
    assert_eq!(before, retired);
    assert!(before.frontiers.wal_cloud_durable_seq >= seed_sequence);
    assert!(
        staging.is_empty(),
        "provider requests during scratch staging {staging:?}"
    );
    assert!(
        draining.is_empty(),
        "provider requests while draining scratch {draining:?}"
    );
    println!(
        "{}",
        json!({"phase":"verified", "rows":ROWS, "staging_provider_requests":staging.len(), "drain_provider_requests":draining.len()})
    );
}
