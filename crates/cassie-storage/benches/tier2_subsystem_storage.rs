#[path = "support/snapshot_range.rs"]
mod snapshot_range;

#[path = "support/heap_lanes.rs"]
mod heap_lanes;

#[cfg(target_os = "linux")]
#[path = "support/cursor_pair.rs"]
mod cursor_pair;

#[cfg(target_os = "linux")]
#[path = "support/sqrzl_hosted.rs"]
mod sqrzl_hosted;

use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_storage::{
    adapter::{Midge, StorageFamily},
    key_codec,
};

type Entry = (Vec<u8>, Vec<u8>);
const ROWS: usize = 1_024;
const WORKLOAD: &str = "tier2_subsystem_storage";

fn main() {
    let mut runner = stress::runner(performance_benchmarks::BenchmarkTier::Tier2, WORKLOAD);
    measure_heap_lanes(&mut runner);
    snapshot_range::measure(&mut runner);
    let lookup = declared_case("prepared_index_lookup", stress::OperationUnit::Lookup);
    let batch = declared_case("prepared_write_batch", stress::OperationUnit::Batch);
    let read = runner.is_enabled(&lookup);
    let write = runner.is_enabled(&batch);
    if !read && !write {
        runner.finish();
        return;
    }
    let started = Instant::now();
    let midge = Midge::new_in_memory("postgres").expect("open shared storage fixture");
    let entries = (0..ROWS)
        .map(|row| (index_key(row), index_value(row)))
        .collect::<Vec<_>>();
    commit_batch(&midge, &entries);
    should_read_the_entire_shared_fixture(&midge, &entries);
    let shared_setup = started.elapsed();
    if read {
        runner.measure_counted_batch(
            lookup.metadata("setup_time_ns", shared_setup.as_nanos().max(1).to_string()),
            4,
            || {
                for (key, expected) in &entries {
                    let value = midge
                        .raw_get(StorageFamily::Data, key)
                        .expect("indexed lookup")
                        .expect("fixture row");
                    assert_eq!(&value, expected);
                }
                u64::try_from(entries.len()).expect("lookup count fits")
            },
        );
    }
    if write {
        let start = Instant::now();
        let replacement = (0..ROWS)
            .map(|row| (index_key(row), index_value(row + ROWS)))
            .collect::<Vec<_>>();
        should_replace_and_restore_every_value(&midge, &entries, &replacement);
        let setup = (shared_setup + start.elapsed())
            .as_nanos()
            .max(1)
            .to_string();
        let batches = [&entries, &replacement];
        let mut active = 0;
        runner.measure_counted(batch.metadata("setup_time_ns", setup), || {
            active ^= 1;
            commit_batch(&midge, batches[active]);
            1
        });
        should_read_the_entire_shared_fixture(&midge, batches[active]);
    }
    runner.finish();
    #[cfg(target_os = "linux")]
    cursor_pair::run_if_selected();
    #[cfg(target_os = "linux")]
    sqrzl_hosted::run_if_selected();
}

fn measure_heap_lanes(runner: &mut stress::CassieStressRunner) {
    let cases = heap_lanes::CASES
        .iter()
        .map(|lanes| {
            let case = stress::StressCase::new("heap_lane_scan", lanes.scale).runtime_contract(
                stress::FixtureDeclaration::new(
                    performance_benchmarks::FixtureClass::Subsystem,
                    heap_lanes::ROWS,
                    "tier2_subsystem_storage/heap_lanes_2k",
                ),
                stress::OperationUnit::Row,
            );
            (case, lanes)
        })
        .filter(|(case, _)| runner.is_enabled(case))
        .collect::<Vec<_>>();
    if cases.is_empty() {
        return;
    }
    let started = Instant::now();
    let tables = heap_lanes::HeapLanes::generate();
    let setup_time_ns = started.elapsed().as_nanos().max(1).to_string();
    for (case, lanes) in cases {
        tables.scan(lanes);
        runner.measure_counted_batch(
            case.metadata("setup_time_ns", setup_time_ns.clone())
                .parameter("selected_fields", lanes.fields.len().to_string()),
            1,
            || tables.scan(lanes),
        );
    }
}

fn declared_case(workload: &str, unit: stress::OperationUnit) -> stress::StressCase {
    stress::StressCase::new(workload, "1k").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            ROWS,
            "tier2_subsystem_storage/1k",
        ),
        unit,
    )
}

fn index_key(row: usize) -> Vec<u8> {
    key_codec::encode_key(b"benchmark-index", &[format!("{row:04}").as_bytes()])
}

fn index_value(row: usize) -> Vec<u8> {
    format!("document-{row:04}").into_bytes()
}

fn commit_batch(midge: &Midge, entries: &[Entry]) {
    let mut tx = midge
        .begin_raw_family_adapter_tx(
            StorageFamily::Data,
            cntryl_midge::TransactionMode::ReadWrite,
        )
        .expect("begin committed benchmark batch");
    for (key, value) in entries {
        tx.put(key.clone(), value.clone(), None)
            .expect("stage committed benchmark row");
    }
    tx.commit(midge.write_options_buffered())
        .expect("commit benchmark batch");
}

fn should_read_the_entire_shared_fixture(midge: &Midge, entries: &[Entry]) {
    // Arrange
    assert_eq!(entries.len(), ROWS);
    for (row, (key, expected)) in entries.iter().enumerate() {
        // Act
        let actual = midge
            .raw_get(StorageFamily::Data, key)
            .expect("read fixture row");
        // Assert
        assert_eq!(key, &index_key(row));
        assert_eq!(actual.as_ref(), Some(expected));
    }
}

fn should_replace_and_restore_every_value(
    midge: &Midge,
    original: &[Entry],
    replacement: &[Entry],
) {
    // Arrange
    assert_eq!(original.len(), replacement.len());
    for ((key, value), (other_key, other_value)) in original.iter().zip(replacement) {
        assert_eq!(key, other_key);
        assert_ne!(value, other_value);
    }
    // Act
    commit_batch(midge, replacement);
    // Assert
    should_read_the_entire_shared_fixture(midge, replacement);
    commit_batch(midge, original);
    should_read_the_entire_shared_fixture(midge, original);
}
