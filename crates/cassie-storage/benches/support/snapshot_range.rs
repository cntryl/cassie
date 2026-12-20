use std::{hint::black_box, ops::ControlFlow, time::Instant};

use cassie_bench_support::{performance_benchmarks::FixtureClass, stress};
use cassie_storage::{
    adapter::{AdapterTransaction, Midge, StorageFamily},
    key_codec::{encode_key, encode_prefix},
};
use cntryl_midge::{MidgeError, Query, TransactionMode};

const FAMILY: &[u8] = b"benchmark-range";
const TENANT: &[u8] = b"tenant-7";
const ROWS: u32 = 1_024;
const START: u32 = 384;
const END: u32 = 640;
const CHANGED_ROW: u32 = 511;
const REPLACEMENT: u32 = 4_096;

fn should_visit_exact_range_at_snapshot_epoch(
    snapshot: &AdapterTransaction,
    query: &Query,
    changed: bool,
) {
    // Arrange
    let expected_value = |row| {
        if changed && row == CHANGED_ROW {
            REPLACEMENT
        } else {
            row
        }
    };
    // Act
    let mut entries = snapshot.scan(query).expect("scan preflight range");
    // Assert
    for row in START..END {
        let (key, value) = entries
            .next()
            .expect("all bounded rows")
            .expect("preflight entry");
        let expected_key = format!("cassie\0\x01\0benchmark-range\0tenant-7\0{row:04}");
        assert_eq!(key.as_ref(), expected_key.as_bytes());
        assert_eq!(value.as_ref(), &expected_value(row).to_be_bytes());
    }
    assert!(entries.next().is_none());
    let expected_sum = (START..END).map(|row| u64::from(expected_value(row))).sum();
    assert_eq!(
        completed_scan(snapshot, query),
        (u64::from(END - START), expected_sum)
    );
}

fn row_key(row: u32) -> Vec<u8> {
    encode_key(FAMILY, &[TENANT, format!("{row:04}").as_bytes()])
}

fn range() -> Query {
    Query::new()
        .prefix(encode_prefix(FAMILY, &[TENANT]).into())
        .start_key(row_key(START).into())
        .end_key(row_key(END).into())
}

fn completed_scan(snapshot: &AdapterTransaction, query: &Query) -> (u64, u64) {
    snapshot
        .try_fold_scan::<_, MidgeError>(query, (0, 0), |(rows, total), key, value| {
            black_box(key);
            let decoded = u32::from_be_bytes(value.try_into().expect("four-byte fixture value"));
            Ok(ControlFlow::Continue((
                rows + 1,
                total + u64::from(decoded),
            )))
        })
        .expect("scan borrowed range")
}

fn seed(midge: &Midge) {
    let mut tx = midge
        .begin_raw_family_adapter_tx(StorageFamily::Data, TransactionMode::ReadWrite)
        .expect("begin memory fixture writes");
    for row in 0..ROWS {
        tx.put(row_key(row), row.to_be_bytes().to_vec(), None)
            .expect("stage fixture row");
    }
    tx.commit(midge.write_options_buffered())
        .expect("commit fixture rows");
}

pub fn measure(runner: &mut stress::CassieStressRunner) {
    let case = stress::StressCase::new("storage_snapshot_range", "1k-snapshot").runtime_contract(
        stress::FixtureDeclaration::new(
            FixtureClass::Subsystem,
            usize::try_from(ROWS).expect("fixture rows fit"),
            "tier2_subsystem_storage/snapshot_range",
        ),
        stress::OperationUnit::Row,
    );
    if !runner.is_enabled(&case) {
        return;
    }
    let started = Instant::now();
    let midge = Midge::new_in_memory("postgres").expect("open range fixture");
    seed(&midge);
    let query = range();
    let snapshot = midge
        .begin_raw_family_adapter_tx(StorageFamily::Data, TransactionMode::ReadOnly)
        .expect("hold original range snapshot");
    should_visit_exact_range_at_snapshot_epoch(&snapshot, &query, false);
    midge
        .raw_put(
            StorageFamily::Data,
            &row_key(CHANGED_ROW),
            &REPLACEMENT.to_be_bytes(),
        )
        .expect("publish a newer value");
    should_visit_exact_range_at_snapshot_epoch(&snapshot, &query, false);
    {
        let fresh = midge
            .begin_raw_family_adapter_tx(StorageFamily::Data, TransactionMode::ReadOnly)
            .expect("open fresh range snapshot");
        should_visit_exact_range_at_snapshot_epoch(&fresh, &query, true);
    }
    runner.measure_counted_batch(
        case.metadata(
            "setup_time_ns",
            started.elapsed().as_nanos().max(1).to_string(),
        )
        .parameter("operations_per_invocation", (END - START).to_string()),
        1,
        || {
            let (rows, total) = completed_scan(&snapshot, &query);
            black_box(total);
            rows
        },
    );
}
