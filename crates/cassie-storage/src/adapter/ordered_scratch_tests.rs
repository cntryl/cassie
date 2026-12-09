use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use cassie_core::types::{DataType, FieldSchema, Schema};
use cntryl_midge::{
    DurabilityFrontiersSnapshot, MidgeError, OpenOptions, OrderedScratchLimits,
    OrderedScratchReader, OrderedScratchWriter,
};
use serde_json::json;

use super::storage_config::WritePolicy;
use super::{DocumentWriteBatchOptions, Midge};

mod cloud;
mod interruption;

const HANG_GUARD: Duration = Duration::from_secs(30);
const SORT_LIMITS: OrderedScratchLimits = OrderedScratchLimits {
    memory_bytes: 14 * 1024,
    disk_bytes: 128 * 1024,
};
const LOCAL_DISK_BYTES: u64 = 512 * 1024;
const ONE_LARGE_RUN_BYTES: u64 = 12 * 1024;
const LARGE_VALUE: [u8; 8 * 1024] = [0x55; 8 * 1024];
const ROWS: u16 = 256;

struct ScratchDirectory(PathBuf);

impl ScratchDirectory {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("cassie-ordered-scratch-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).expect("create isolated local Midge directory");
        Self(path)
    }

    fn open(&self, disk_bytes: u64) -> Midge {
        let options = OpenOptions::local(&self.0)
            .local_storage_budget(disk_bytes)
            .build()
            .expect("build explicit local options");
        let store = Midge::open_with_write_policy(options, "postgres", WritePolicy::Local, false)
            .expect("open Cassie Midge adapter");
        store
            .ensure_families_ready()
            .expect("initialize Cassie storage");
        store
    }

    fn live_run_bytes(&self) -> BTreeMap<PathBuf, u64> {
        // Observe the published 0.11.0 local run layout without changing it.
        let owners = match fs::read_dir(self.0.join("txn/ordered-scratch")) {
            Ok(owners) => owners,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return BTreeMap::new(),
            Err(error) => panic!("read ordered scratch directory: {error}"),
        };
        owners
            .map(|owner| {
                let owner = owner.expect("read scratch owner").path();
                let sum = fs::read_dir(&owner)
                    .expect("read owner's run files")
                    .map(|entry| {
                        let entry = entry.expect("read run file");
                        assert_eq!(entry.path().extension(), Some(std::ffi::OsStr::new("run")));
                        let metadata = entry.metadata().expect("read run metadata");
                        assert!(metadata.is_file());
                        metadata.len()
                    })
                    .sum();
                (owner, sum)
            })
            .collect()
    }
}

impl Drop for ScratchDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn scratch_key(ordinal: u16) -> [u8; 1] {
    [u8::try_from((ROWS - 1 - ordinal) % 7).expect("scratch key fits in a byte")]
}

fn scratch_value(tag: u8, ordinal: u16) -> [u8; 128] {
    let mut value = [tag; 128];
    value[..2].copy_from_slice(&ordinal.to_be_bytes());
    value
}

fn write_sort_rows(writer: &mut OrderedScratchWriter, tag: u8) {
    for ordinal in 0..ROWS {
        writer
            .push(&scratch_key(ordinal), &scratch_value(tag, ordinal))
            .expect("stage scratch record");
    }
}

fn assert_sorted_rows(mut reader: OrderedScratchReader, tag: u8) {
    let mut expected = (0..ROWS).collect::<Vec<_>>();
    expected.sort_by_key(|&ordinal| scratch_key(ordinal));
    for ordinal in expected {
        let record = reader
            .next_record()
            .expect("read ordered record")
            .expect("record present");
        assert_eq!(record.key(), scratch_key(ordinal));
        assert_eq!(record.value(), scratch_value(tag, ordinal));
    }
    assert!(reader
        .next_record()
        .expect("exhaust ordered reader")
        .is_none());
}

fn durable_state(store: &Midge) -> (DurabilityFrontiersSnapshot, u64) {
    let metrics = store.engine.metrics();
    let runtime = metrics
        .get_runtime_metrics_with_timeout(HANG_GUARD)
        .expect("read Midge runtime counters");
    (metrics.get_durability_frontiers(), runtime.wal_append_count)
}

fn seed_durable_row(store: &Midge, collection: &str, id: &str, payload: serde_json::Value) {
    store
        .create_collection(
            collection,
            Schema {
                fields: vec![FieldSchema {
                    name: "value".to_owned(),
                    data_type: DataType::Text,
                    nullable: false,
                }],
            },
        )
        .expect("create source collection");
    let mut options = DocumentWriteBatchOptions::buffered(store.write_options_replayable());
    // Keep later buffered derived writes out of the durability baseline.
    options.refresh_after_commit = false;
    store
        .put_document_with_stats_and_options(collection, Some(id.to_owned()), payload, &options)
        .expect("acknowledge a buffered Cassie row");

    let metrics = store.engine.metrics();
    let seed_sequence = metrics
        .get_runtime_metrics_with_timeout(HANG_GUARD)
        .expect("read committed seed sequence")
        .current_sequence;
    let deadline = Instant::now() + HANG_GUARD;
    while metrics.get_durability_frontiers().wal_local_durable_seq < seed_sequence {
        assert!(
            Instant::now() < deadline,
            "normal buffered WAL sync did not cover seed sequence {seed_sequence}"
        );
        std::thread::park_timeout(Duration::from_millis(2));
    }
}

#[test]
fn should_read_independent_spilled_sorts_without_publishing_storage() {
    // Arrange
    let directory = ScratchDirectory::new();
    let mut store = directory.open(LOCAL_DISK_BYTES);
    let collection = "scratch_source";
    let id = "durable";
    let payload = json!({"value": "persisted"});
    seed_durable_row(&store, collection, id, payload.clone());
    let before = durable_state(&store);
    let original_families = store
        .physical_family_names_for_test()
        .expect("read Cassie family names");
    let mut first = store
        .engine
        .open_ordered_scratch(SORT_LIMITS)
        .expect("open first scratch owner");
    let mut second = store
        .engine
        .open_ordered_scratch(SORT_LIMITS)
        .expect("open second scratch owner");

    // Act
    write_sort_rows(&mut first, 0x11);
    let first_spill = directory.live_run_bytes();
    write_sort_rows(&mut second, 0x22);
    let both_spills = directory.live_run_bytes();
    let during = durable_state(&store);
    let first_reader = first.finish().expect("finish first scratch sort");
    let second_reader = second.finish().expect("finish second scratch sort");
    assert_sorted_rows(first_reader, 0x11);
    let second_remaining = directory.live_run_bytes();
    assert_sorted_rows(second_reader, 0x22);
    let after = durable_state(&store);
    let families_after = store
        .physical_family_names_for_test()
        .expect("read family names after scratch");
    let exhausted = directory.live_run_bytes();
    store
        .engine
        .shutdown(HANG_GUARD)
        .expect("cleanly stop Midge");
    drop(store);

    let mut reopened = directory.open(LOCAL_DISK_BYTES);
    let rows = reopened
        .scan_documents(collection)
        .expect("read reopened Cassie collection");
    let scratch_after_reopen = directory.live_run_bytes();
    reopened
        .engine
        .shutdown(HANG_GUARD)
        .expect("cleanly stop reopened Midge");

    // Assert
    assert_eq!(first_spill.len(), 1);
    let (first_owner, _) = first_spill.first_key_value().expect("first spilled owner");
    assert_eq!(both_spills.len(), 2);
    assert!(both_spills.contains_key(first_owner));
    assert!(both_spills
        .values()
        .all(|&bytes| bytes != 0 && bytes <= SORT_LIMITS.disk_bytes));
    assert_eq!(second_remaining.len(), 1);
    let (second_owner, &second_bytes) = second_remaining
        .first_key_value()
        .expect("second spilled owner");
    assert_ne!(first_owner, second_owner);
    assert!(both_spills.contains_key(second_owner));
    assert!(second_bytes > 0);
    assert!(before.0.current_sequence > 0);
    assert!(before.0.wal_local_durable_seq >= before.0.current_sequence);
    assert!(before.1 > 0);
    assert_eq!(during, before);
    assert_eq!(after, before);
    assert_eq!(families_after, original_families);
    assert_eq!(exhausted, BTreeMap::new());
    assert_eq!(scratch_after_reopen, BTreeMap::new());
    let [row] = rows.as_slice() else {
        panic!(
            "expected exactly one durable Cassie row, got {}",
            rows.len()
        );
    };
    assert_eq!(row.id, id);
    assert_eq!(row.payload, payload);
}

fn stage_one_large_run(writer: &mut OrderedScratchWriter) {
    // Either record fits alone in 14 KiB. The second forces the first to disk.
    writer.push(b"b", &LARGE_VALUE).expect("stage large record");
    writer
        .push(b"a", &LARGE_VALUE)
        .expect("spill first large record");
}

#[test]
fn should_rollback_spill_after_reaching_the_owner_disk_quota() {
    // Arrange
    let directory = ScratchDirectory::new();
    let mut store = directory.open(LOCAL_DISK_BYTES);
    let limits = OrderedScratchLimits {
        disk_bytes: ONE_LARGE_RUN_BYTES,
        ..SORT_LIMITS
    };
    let mut writer = store
        .engine
        .open_ordered_scratch(limits)
        .expect("open one-run owner");
    stage_one_large_run(&mut writer);
    let admitted = directory.live_run_bytes();

    // Act
    let refusal = writer.push(b"c", &LARGE_VALUE);
    let remaining = directory.live_run_bytes();
    let terminal = writer.push(b"d", b"small");
    drop(writer);
    store
        .engine
        .shutdown(HANG_GUARD)
        .expect("cleanly stop Midge");

    // Assert
    assert_eq!(admitted.len(), 1);
    assert!(admitted
        .values()
        .all(|&bytes| bytes >= 8 * 1024 && bytes <= limits.disk_bytes));
    assert!(
        matches!(refusal, Err(MidgeError::NoSpace(_))),
        "{refusal:?}"
    );
    assert!(
        matches!(terminal, Err(MidgeError::Aborted(_))),
        "{terminal:?}"
    );
    assert_eq!(remaining, BTreeMap::new());
}

#[test]
fn should_reclaim_shared_scratch_capacity_when_an_owner_retires() {
    // Arrange
    let directory = ScratchDirectory::new();
    let mut store = directory.open(ONE_LARGE_RUN_BYTES);
    let mut owner = store
        .engine
        .open_ordered_scratch(SORT_LIMITS)
        .expect("open scratch owner");
    stage_one_large_run(&mut owner);
    let original = directory.live_run_bytes();
    let mut blocked = store
        .engine
        .open_ordered_scratch(SORT_LIMITS)
        .expect("open competing owner");
    blocked
        .push(b"b", &LARGE_VALUE)
        .expect("stage competing record");
    let cancellation = owner.cancellation_handle();

    // Act
    let refusal = blocked.push(b"a", &LARGE_VALUE);
    let after_refusal = directory.live_run_bytes();
    cancellation.cancel();
    let after_cancel = directory.live_run_bytes();
    let cancelled = owner.push(b"c", b"small");
    let mut next = store
        .engine
        .open_ordered_scratch(SORT_LIMITS)
        .expect("open replacement owner");
    stage_one_large_run(&mut next);
    let after_reuse = directory.live_run_bytes();
    drop(next);
    let after_drop = directory.live_run_bytes();
    let mut last = store
        .engine
        .open_ordered_scratch(SORT_LIMITS)
        .expect("open owner after drop");
    stage_one_large_run(&mut last);
    let after_second_reuse = directory.live_run_bytes();
    drop(last);
    drop(owner);
    drop(blocked);
    let mut healthy = store
        .engine
        .open_ordered_scratch(SORT_LIMITS)
        .expect("open a new scratch sort");
    healthy
        .push(b"key", b"new owner")
        .expect("stage a new value");
    let mut reader = healthy.finish().expect("finish the new sort");
    let record = reader
        .next_record()
        .expect("read the new sort")
        .expect("record present");
    let finished = reader.next_record().expect("exhaust the new sort");
    drop(reader);
    store
        .engine
        .shutdown(HANG_GUARD)
        .expect("cleanly stop Midge");

    // Assert
    assert_eq!(original.len(), 1);
    assert!(original
        .values()
        .all(|bytes| (8 * 1024..=ONE_LARGE_RUN_BYTES).contains(bytes)));
    assert!(
        matches!(refusal, Err(MidgeError::NoSpace(_))),
        "{refusal:?}"
    );
    assert_eq!(after_refusal, original);
    assert_eq!(after_cancel, BTreeMap::new());
    assert!(
        matches!(cancelled, Err(MidgeError::Aborted(_))),
        "{cancelled:?}"
    );
    assert_eq!(after_reuse.len(), 1);
    assert_eq!(after_reuse.values().next(), original.values().next());
    assert_eq!(after_drop, BTreeMap::new());
    assert_eq!(after_second_reuse.len(), 1);
    assert_eq!(after_second_reuse.values().next(), original.values().next());
    assert_eq!(record.key(), b"key");
    assert_eq!(record.value(), b"new owner");
    assert!(finished.is_none());
}
