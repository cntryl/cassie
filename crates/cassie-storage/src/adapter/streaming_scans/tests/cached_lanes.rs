//! Whole-relation typed lanes served from the lane cache match a storage
//! scan of the same snapshot, and stop serving once the relation changes.

use cassie_core::types::lanes::{LaneValidity, RawLanes};
use cassie_core::types::{DataType, FieldSchema, Schema};
use serde_json::json;

use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{LaneCacheMetrics, MidgeRowCursor};
use cassie_runtime::controls::scan_control::query_scan_control_test_guard;

use super::{Midge, RowDecode};

const TABLES: [&str; 2] = ["cached_lanes", "cached_lanes_other"];

fn fixture() -> Midge {
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    midge.ensure_families_ready().expect("families");
    for table in TABLES {
        let fields = vec![FieldSchema {
            name: "qty".to_owned(),
            data_type: DataType::BigInt,
            nullable: false,
        }];
        midge
            .create_collection(table, Schema { fields })
            .expect("heap");
    }
    for qty in 1..=3 {
        put(&midge, TABLES[0], qty);
    }
    midge
}

fn put(midge: &Midge, table: &str, qty: i64) {
    midge
        .put_document(table, Some(format!("row-{qty:04}")), json!({"qty": qty}))
        .expect("row");
}

fn cursor(midge: &Midge) -> MidgeRowCursor {
    midge
        .open_row_cursor(
            TABLES[0],
            RowDecode::ProjectedHistorical(vec!["qty".to_owned()]),
        )
        .expect("open")
        .expect("cursor")
}

/// Every `qty` the cursor yields, in pages of two rows.
fn drain(midge: &Midge, mut source: MidgeRowCursor) -> Vec<i64> {
    let owner = TestRequest::default();
    let request = owner.context();
    let mut values = Vec::new();
    loop {
        let page = source
            .try_next_lanes(midge, 2, &request)
            .expect("read")
            .expect("eligible");
        if page.rows() == 0 {
            break;
        }
        match &page.lanes()[0] {
            RawLanes::I64 {
                values: lane,
                validity: LaneValidity::AllValid,
            } => values.extend_from_slice(lane),
            other => panic!("not a NULL-free integer lane: {other:?}"),
        }
    }
    values
}

fn scan(midge: &Midge) -> Vec<i64> {
    drain(midge, cursor(midge))
}

fn counts(metrics: LaneCacheMetrics) -> (u64, u64) {
    (metrics.hits, metrics.fills)
}

#[test]
fn should_serve_a_repeated_scan_of_an_unchanged_table_from_the_lane_cache() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();

    // Act
    let scans = [scan(&midge), scan(&midge), scan(&midge)];

    // Assert
    assert_eq!(scans, [vec![1, 2, 3], vec![1, 2, 3], vec![1, 2, 3]]);
    assert_eq!(counts(midge.lane_cache_metrics()), (1, 1));
}

#[test]
fn should_read_an_inserted_row_after_the_table_was_cached() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    scan(&midge);
    scan(&midge);

    // Act
    put(&midge, TABLES[0], 4);
    let after = scan(&midge);

    // Assert
    assert_eq!(after, [1, 2, 3, 4]);
    assert_eq!(midge.lane_cache_metrics().hits, 0);
}

#[test]
fn should_not_read_a_deleted_row_after_the_table_was_cached() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    scan(&midge);
    scan(&midge);

    // Act
    midge
        .delete_document(TABLES[0], "row-0002")
        .expect("delete");
    let after = scan(&midge);

    // Assert
    assert_eq!(after, [1, 3]);
}

#[test]
fn should_keep_serving_a_table_while_another_table_changes() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    scan(&midge);
    scan(&midge);

    // Act
    put(&midge, TABLES[1], 9);
    let after = scan(&midge);

    // Assert
    assert_eq!(after, [1, 2, 3]);
    assert_eq!(counts(midge.lane_cache_metrics()), (1, 1));
}

#[test]
fn should_not_serve_an_older_snapshot_from_lanes_cached_after_a_change() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    let older = cursor(&midge);
    put(&midge, TABLES[0], 4);
    scan(&midge);
    scan(&midge);

    // Act
    let before_change = drain(&midge, older);

    // Assert
    assert_eq!(before_change, [1, 2, 3]);
    assert_eq!(counts(midge.lane_cache_metrics()), (0, 1));
}

#[test]
fn should_scan_storage_when_the_lane_cache_budget_is_zero() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture();
    midge.configure_lane_cache_budget(0);

    // Act
    let scans = [scan(&midge), scan(&midge), scan(&midge)];

    // Assert
    assert_eq!(scans, [vec![1, 2, 3], vec![1, 2, 3], vec![1, 2, 3]]);
    assert_eq!(counts(midge.lane_cache_metrics()), (0, 0));
}
