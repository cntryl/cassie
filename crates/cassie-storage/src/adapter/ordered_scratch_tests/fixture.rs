//! Common fixture and exact ordered-record oracle for local and cloud tests.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use cassie_core::types::{DataType, FieldSchema, Schema};
use cntryl_midge::{
    DurabilityFrontiersSnapshot, OrderedScratchLimits, OrderedScratchReader, OrderedScratchWriter,
};

use super::{DocumentWriteBatchOptions, Midge};

pub(super) const HANG_GUARD: Duration = Duration::from_secs(30);
pub(super) const SORT_LIMITS: OrderedScratchLimits = OrderedScratchLimits {
    memory_bytes: 14 * 1024,
    disk_bytes: 128 * 1024,
};
pub(super) const ROWS: u16 = 256;

pub(super) struct ScratchDirectory(pub(super) PathBuf);

impl ScratchDirectory {
    pub(super) fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("cassie-ordered-scratch-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).expect("create isolated local Midge directory");
        Self(path)
    }

    pub(super) fn live_run_bytes(&self) -> BTreeMap<PathBuf, u64> {
        // Observe the published 0.12.0 run layout without changing it. Simulated
        // cloud storage keeps its local files in `cache`.
        ["txn/ordered-scratch", "cache/txn/ordered-scratch"]
            .into_iter()
            .filter_map(|runs| match fs::read_dir(self.0.join(runs)) {
                Ok(owners) => Some(owners),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => panic!("read ordered scratch directory: {error}"),
            })
            .flatten()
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

pub(super) fn write_sort_rows(writer: &mut OrderedScratchWriter, tag: u8) {
    for ordinal in 0..ROWS {
        writer
            .push(&scratch_key(ordinal), &scratch_value(tag, ordinal))
            .expect("stage scratch record");
    }
}

pub(super) fn assert_sorted_rows(mut reader: OrderedScratchReader, tag: u8) {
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

pub(super) fn durable_state(store: &Midge) -> (DurabilityFrontiersSnapshot, u64) {
    let metrics = store.engine.metrics();
    let runtime = metrics
        .get_runtime_metrics_with_timeout(HANG_GUARD)
        .expect("read Midge runtime counters");
    (metrics.get_durability_frontiers(), runtime.wal_append_count)
}

pub(super) fn seed_durable_row(
    store: &Midge,
    collection: &str,
    id: &str,
    payload: serde_json::Value,
) {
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

/// Waits until the provider holds everything that opening the store wrote.
/// Returns the sequence that it covers.
pub(super) fn drain_publication(store: &Midge) -> u64 {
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
