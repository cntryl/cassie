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

fn projected_fixture(nullable: bool) -> (Midge, TestRequest) {
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    midge.ensure_families_ready().expect("families");
    let fields = vec![
        FieldSchema {
            name: "measure".to_owned(),
            data_type: DataType::BigInt,
            nullable,
        },
        FieldSchema {
            name: "qty".to_owned(),
            data_type: DataType::BigInt,
            nullable: false,
        },
    ];
    midge
        .create_collection(TABLES[0], Schema { fields })
        .expect("heap");
    for id in 0..11 {
        let measure = if nullable && id == 2 {
            serde_json::Value::Null
        } else {
            json!(id * 10)
        };
        let qty = if matches!(id, 1 | 4 | 8) { 4 } else { 9 };
        midge
            .put_document(
                TABLES[0],
                Some(format!("row-{id:04}")),
                json!({"measure": measure, "qty": qty}),
            )
            .expect("row");
    }
    let owner = TestRequest::default();
    for _ in 0..2 {
        let mut cursor = projected_cursor(&midge);
        while cursor
            .try_next_lanes(&midge, 2, &owner.context())
            .expect("read")
            .expect("eligible")
            .rows()
            > 0
        {}
    }
    assert_eq!(midge.lane_cache_metrics().fills, 1);
    (midge, owner)
}

fn projected_cursor(midge: &Midge) -> MidgeRowCursor {
    midge
        .open_row_cursor(
            TABLES[0],
            RowDecode::ProjectedHistorical(vec!["qty".to_owned(), "measure".to_owned()]),
        )
        .expect("open")
        .expect("cursor")
}

#[test]
fn should_pack_sparse_cached_rows_in_source_order() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let (midge, owner) = projected_fixture(false);
    let mut cursor = projected_cursor(&midge);

    // Act
    let mut read = || {
        cursor
            .try_next_lanes_with_integer_filter(&midge, 2, &owner.context(), "qty", 3..=4)
            .expect("read")
            .expect("eligible")
    };
    let pages = [read(), read(), read()];

    // Assert
    assert_eq!(
        pages.each_ref().map(super::super::LanePage::rows),
        [2, 1, 0]
    );
    assert_eq!(
        pages
            .iter()
            .map(super::super::LanePage::examined_rows)
            .sum::<usize>(),
        11
    );
    assert_eq!(pages[0].fields(), ["measure", "qty"]);
    assert_eq!(
        pages[0].lanes()[0].value_at(0),
        cassie_core::types::Value::Int64(10)
    );
    assert_eq!(
        pages[0].lanes()[0].value_at(1),
        cassie_core::types::Value::Int64(40)
    );
    assert_eq!(
        pages[1].lanes()[0].value_at(0),
        cassie_core::types::Value::Int64(80)
    );
}

#[test]
fn should_report_inspected_rows_for_an_empty_cached_selection() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let (midge, owner) = projected_fixture(false);
    let mut cursor = projected_cursor(&midge);

    // Act
    let page = cursor
        .try_next_lanes_with_integer_filter(&midge, 2, &owner.context(), "qty", 7..=7)
        .expect("read")
        .expect("eligible");

    // Assert
    assert_eq!(page.rows(), 0);
    assert_eq!(page.examined_rows(), 11);
}

#[test]
fn should_keep_nullable_cached_lanes_unfiltered() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let (midge, owner) = projected_fixture(true);
    let mut cursor = projected_cursor(&midge);

    // Act
    let read = cursor
        .try_next_lanes_with_integer_filter(&midge, 3, &owner.context(), "qty", 4..=4)
        .expect("read")
        .expect("eligible");

    // Assert
    assert_eq!(read.rows(), 3);
    assert_eq!(read.lanes()[0].value_at(2), cassie_core::types::Value::Null);
}

#[test]
fn should_leave_a_refused_cached_page_available() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let (midge, owner) = projected_fixture(false);
    let constrained = TestRequest::with_budget(1);
    let mut cursor = projected_cursor(&midge);

    // Act
    let refused =
        cursor.try_next_lanes_with_integer_filter(&midge, 2, &constrained.context(), "qty", 4..=4);
    let retried = cursor
        .try_next_lanes_with_integer_filter(&midge, 2, &owner.context(), "qty", 4..=4)
        .expect("retry read")
        .expect("eligible");

    // Assert
    assert!(matches!(
        refused,
        Err(crate::adapter::CassieError::ResourceLimit(_))
    ));
    assert_eq!(constrained.current_query_memory_bytes(), 0);
    assert_eq!(retried.rows(), 2);
    assert_eq!(
        retried.lanes()[0].value_at(0),
        cassie_core::types::Value::Int64(10)
    );
    assert_eq!(
        retried.lanes()[0].value_at(1),
        cassie_core::types::Value::Int64(40)
    );
}

#[test]
fn should_refuse_a_changed_cached_predicate_after_output() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let (midge, owner) = projected_fixture(false);
    let mut cursor = projected_cursor(&midge);
    cursor
        .try_next_lanes_with_integer_filter(&midge, 2, &owner.context(), "qty", 4..=4)
        .expect("read")
        .expect("eligible");

    // Act
    let changed =
        cursor.try_next_lanes_with_integer_filter(&midge, 2, &owner.context(), "qty", 9..=9);
    let removed = cursor.try_next_lanes(&midge, 2, &owner.context());
    let continued = cursor
        .try_next_lanes_with_integer_filter(&midge, 2, &owner.context(), "qty", 4..=4)
        .expect("continue")
        .expect("eligible");

    // Assert
    assert!(matches!(
        changed,
        Err(crate::adapter::CassieError::Execution(_))
    ));
    assert!(matches!(
        removed,
        Err(crate::adapter::CassieError::Execution(_))
    ));
    assert_eq!(continued.rows(), 1);
    assert_eq!(
        continued.lanes()[0].value_at(0),
        cassie_core::types::Value::Int64(80)
    );
}
