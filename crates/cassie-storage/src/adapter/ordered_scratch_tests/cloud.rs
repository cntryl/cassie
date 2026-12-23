//! Scratch writes in the configured filesystem-backed cloud simulator.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cntryl_midge::{CloudObjectLayout, OpenOptions};
use serde_json::json;

use super::{
    assert_sorted_rows, durable_state, seed_durable_row, write_sort_rows, Midge, ScratchDirectory,
    WritePolicy, HANG_GUARD, SORT_LIMITS,
};

const PROVIDER_DIRECTORY: &str = "cloud_store";

/// How often opening the seeded store publishes its metadata. The last
/// publication runs in the background and can end after the open returns.
const OPENING_PUBLICATIONS: u64 = 4;

#[test]
fn should_keep_cloud_provider_objects_unchanged_during_local_scratch() {
    // Arrange
    let directory = ScratchDirectory::new();
    let collection = "cloud_scratch_source";
    let id = "durable";
    let payload = json!({"value": "from the simulated provider"});
    let mut seeded = open_cloud(&directory);
    seed_durable_row(&seeded, collection, id, payload.clone());
    let seed_sequence = durable_state(&seeded).0.current_sequence;
    assert!(seeded
        .engine
        .wait_cloud_durable(seed_sequence, HANG_GUARD)
        .expect("wait for the cloud WAL frontier to cover the Cassie row"));
    close_cloud(&mut seeded);
    drop(seeded);

    // Establish the baseline after setup and clean recovery have completed.
    let mut store = open_cloud(&directory);
    wait_for_opening_publications(&store);
    let provider = directory.0.join(PROVIDER_DIRECTORY);
    let provider_before = provider_objects(&provider);
    let wal_before = durable_state(&store);
    let charged_before = scratch_disk_bytes(&store);
    let mut writer = store.engine.open_ordered_scratch(SORT_LIMITS).unwrap();

    // Act
    write_sort_rows(&mut writer, 0x4a);
    let live_runs = directory.live_run_bytes();
    let charged_during = scratch_disk_bytes(&store);
    let provider_during = provider_objects(&provider);
    let wal_during = durable_state(&store);
    assert_sorted_rows(writer.finish().unwrap(), 0x4a);
    let retired_runs = directory.live_run_bytes();
    let charged_after = scratch_disk_bytes(&store);
    let provider_after = provider_objects(&provider);
    let wal_after = durable_state(&store);
    let publications_after = metadata_publications(&store);
    close_cloud(&mut store);
    drop(store);

    let fresh_cache = ScratchDirectory::new();
    fs::rename(&provider, fresh_cache.0.join(PROVIDER_DIRECTORY))
        .expect("preserve only the simulated provider in the fresh cache root");
    let mut reopened = open_cloud(&fresh_cache);
    let rows = reopened.scan_documents(collection).unwrap();
    close_cloud(&mut reopened);

    // Assert
    assert!(provider_before.iter().any(|(key, bytes)| {
        (key.starts_with(CloudObjectLayout::WAL_PREFIX)
            && key.extension() == Some(OsStr::new("wal"))
            || key.starts_with(CloudObjectLayout::SST_PREFIX))
            && !bytes.is_empty()
    }));
    assert_eq!(publications_after, OPENING_PUBLICATIONS);
    assert_same_provider_objects(&provider_before, &provider_during);
    assert_same_provider_objects(&provider_before, &provider_after);
    assert!(wal_before.0.current_sequence >= seed_sequence);
    assert_eq!(wal_during, wal_before);
    assert_eq!(wal_after, wal_before);
    assert_eq!(charged_before, 0);
    assert_eq!(live_runs.len(), 1);
    assert!(charged_during > 0);
    assert_eq!(charged_during, live_runs.values().sum::<u64>());
    assert_eq!(retired_runs, BTreeMap::new());
    assert_eq!(charged_after, charged_before);
    let [row] = rows.as_slice() else {
        panic!(
            "expected one Cassie row from the provider, got {}",
            rows.len()
        );
    };
    assert_eq!(row.id, id);
    assert_eq!(row.payload, payload);
}

fn open_cloud(directory: &ScratchDirectory) -> Midge {
    let options = OpenOptions::cloud_simulated(&directory.0, "cassie-test", "scratch")
        // Reserve time for the test to sample the exact provider lease object.
        .lease_ttl(Duration::from_secs(3600))
        .background_compaction(false)
        .build()
        .expect("build explicit simulated-cloud options");
    let store =
        Midge::open_with_write_policy(options, "postgres", WritePolicy::CloudBackground, false)
            .expect("open Cassie simulated-cloud storage");
    store
        .ensure_families_ready()
        .expect("initialize Cassie storage");
    store
}

fn close_cloud(store: &mut Midge) {
    store
        .engine
        .shutdown(HANG_GUARD)
        .expect("stop cloud fixture");
}

/// Metadata publications to the provider that have finished since the open.
fn metadata_publications(store: &Midge) -> u64 {
    store
        .engine
        .metrics()
        .get_runtime_metrics_with_timeout(HANG_GUARD)
        .expect("read Midge runtime metrics")
        .latency
        .cloud_metadata_mirror
        .count
}

fn wait_for_opening_publications(store: &Midge) {
    let begin = Instant::now();
    loop {
        let finished = metadata_publications(store);
        if finished >= OPENING_PUBLICATIONS {
            return;
        }
        assert!(
            begin.elapsed() < HANG_GUARD,
            "opening published metadata {finished} times, not {OPENING_PUBLICATIONS}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn scratch_disk_bytes(store: &Midge) -> u64 {
    store
        .engine
        .metrics()
        .get_runtime_metrics_with_timeout(HANG_GUARD)
        .expect("read Midge runtime metrics")
        .local_storage
        .expect("simulated cloud uses a hybrid disk ledger")
        .usage
        .transaction_spill_bytes
}

fn provider_objects(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut objects = BTreeMap::new();
    let mut directories = vec![root.to_owned()];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory).expect("list filesystem-backed provider objects") {
            let entry = entry.expect("read provider entry");
            let kind = entry.file_type().expect("read provider entry type");
            let path = entry.path();
            let relative = path.strip_prefix(root).expect("provider-relative key");
            if relative == Path::new(".midge-locks") {
                // FileSystem uses this directory for host-local mutation stripes.
                continue;
            }
            if kind.is_dir() {
                directories.push(path);
            } else {
                assert!(kind.is_file(), "unexpected provider entry {path:?}");
                objects.insert(
                    relative.to_owned(),
                    fs::read(&path).expect("read provider object"),
                );
            }
        }
    }
    objects
}

fn assert_same_provider_objects(
    before: &BTreeMap<PathBuf, Vec<u8>>,
    observed: &BTreeMap<PathBuf, Vec<u8>>,
) {
    let changed = before
        .keys()
        .chain(observed.keys())
        .filter(|key| before.get(*key) != observed.get(*key))
        .collect::<Vec<_>>();
    assert_eq!(changed, Vec::<&PathBuf>::new());
}
