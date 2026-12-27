//! Rows taken one at a time share storage scans without reading differently.

use cassie_core::types::{DataType, FieldSchema, Schema};

use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{MidgeRowCursor, StorageFamily};
use crate::catalog::collections::{CollectionMeta, CollectionStorageMode};
use cassie_runtime::controls::scan_control::query_scan_control_test_guard;

use super::{CassieError, Midge, RowDecode};

const TABLE: &str = "read_ahead";

fn fixture(mode: CollectionStorageMode, rows: usize, text: &str) -> Midge {
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    midge.ensure_families_ready().expect("families");
    midge
        .create_collection_with_meta(
            TABLE,
            &Schema {
                fields: vec![FieldSchema {
                    name: "label".into(),
                    data_type: DataType::Text,
                    nullable: true,
                }],
            },
            &CollectionMeta::new_with_storage_mode(TABLE, None, mode),
        )
        .expect("create table");
    for index in 0..rows {
        midge
            .put_document(
                TABLE,
                Some(format!("{index:04}")),
                serde_json::json!({"label": format!("{text}{index}")}),
            )
            .expect("seed row");
    }
    midge
}

fn cursor(midge: &Midge) -> MidgeRowCursor {
    midge
        .open_row_cursor(TABLE, RowDecode::Full)
        .expect("open")
        .expect("cursor")
}

/// The next row's ID and label, taken singly.
fn take(
    cursor: &mut MidgeRowCursor,
    midge: &Midge,
    owner: &TestRequest,
) -> Option<(String, String)> {
    let row = cursor
        .next_accounted_document(midge, &owner.context())
        .expect("row")?;
    let label = row.document().payload["label"].as_str().expect("label");
    Some((row.id().to_owned(), label.to_owned()))
}

fn expected(rows: std::ops::Range<usize>, text: &str) -> Vec<(String, String)> {
    rows.map(|index| (format!("{index:04}"), format!("{text}{index}")))
        .collect()
}

#[test]
fn should_share_storage_scans_between_rows_taken_one_at_a_time() {
    for mode in [
        CollectionStorageMode::RowStore,
        CollectionStorageMode::ColumnStore,
    ] {
        // Arrange
        let _guard = query_scan_control_test_guard();
        let midge = fixture(mode, 300, "row ");
        let owner = TestRequest::default();
        let mut source = cursor(&midge);
        let (entries, scans) = (
            midge.query_scan_entries_for_diagnostics(),
            midge.query_scans_opened_for_diagnostics(),
        );

        // Act
        let rows: Vec<_> = std::iter::from_fn(|| take(&mut source, &midge, &owner)).collect();

        // Assert
        assert_eq!(rows, expected(0..300, "row "));
        // Pages of 2, 8, 32, 128 and then the remaining 130 rows.
        assert_eq!(midge.query_scans_opened_for_diagnostics() - scans, 5);
        if mode == CollectionStorageMode::RowStore {
            assert_eq!(midge.query_scan_entries_for_diagnostics() - entries, 300);
        }
        drop(source);
        assert_eq!(owner.current_query_memory_bytes(), 0);
    }
}

/// Refs #1867
#[test]
fn should_finish_an_empty_or_exact_storage_page_without_losing_rows() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    for mode in [
        CollectionStorageMode::RowStore,
        CollectionStorageMode::ColumnStore,
    ] {
        for row_count in [0, 256] {
            let midge = fixture(mode, row_count, "row ");
            let owner = TestRequest::default();
            let mut source = cursor(&midge);
            let scans = midge.query_scans_opened_for_diagnostics();
            let reads = midge.query_scan_entries_for_diagnostics();

            // Act
            let page = source
                .next_accounted_rows(&midge, 256, &owner.context())
                .expect("page");
            let page_scans = midge.query_scans_opened_for_diagnostics() - scans;
            let next = source
                .next_accounted_rows(&midge, 256, &owner.context())
                .expect("EOF");
            let end_scans = midge.query_scans_opened_for_diagnostics() - scans;

            // Assert
            let actual: Vec<_> = page
                .iter()
                .map(|row| {
                    (
                        row.id().to_owned(),
                        row.document().payload["label"]
                            .as_str()
                            .expect("label")
                            .to_owned(),
                    )
                })
                .collect();
            assert_eq!(actual, expected(0..row_count, "row "), "{mode:?}");
            assert!(next.is_empty(), "{mode:?}");
            if mode == CollectionStorageMode::RowStore {
                assert_eq!(
                    midge.query_scan_entries_for_diagnostics() - reads,
                    u64::try_from(row_count).expect("page count")
                );
                assert_eq!(page_scans, 1);
                assert_eq!(end_scans, if row_count == 0 { 1 } else { 2 });
            }
            drop((source, page, next));
            assert_eq!(owner.current_query_memory_bytes(), 0);
        }
    }
}

#[test]
fn should_continue_in_order_when_the_caller_changes_how_many_rows_it_takes() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture(CollectionStorageMode::RowStore, 40, "row ");
    let owner = TestRequest::default();
    let mut source = cursor(&midge);
    let mut ids = Vec::new();

    // Act
    for count in [1, 3, 1, 20, 2, 100] {
        let rows = source
            .next_accounted_rows(&midge, count, &owner.context())
            .expect("rows");
        ids.extend(rows.iter().map(|row| row.id().to_owned()));
    }
    let end = source
        .next_accounted_document(&midge, &owner.context())
        .expect("end");

    // Assert
    let all: Vec<_> = (0..40).map(|index| format!("{index:04}")).collect();
    assert_eq!(ids, all);
    assert!(end.is_none());
}

#[test]
fn should_report_a_damaged_row_only_when_it_is_reached() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture(CollectionStorageMode::RowStore, 3, "row ");
    let schema = midge.row_schema(TABLE).expect("schema");
    midge
        .raw_put(
            StorageFamily::Data,
            &Midge::row_key(schema.relation_id, "0001"),
            &[u8::MAX],
        )
        .expect("damaged row");
    let owner = TestRequest::default();
    let mut source = cursor(&midge);

    // Act
    let first = source.next_accounted_document(&midge, &owner.context());
    let second = source.next_accounted_document(&midge, &owner.context());

    // Assert
    assert_eq!(
        first.expect("sound row").map(|row| row.id().to_owned()),
        Some("0000".to_owned())
    );
    assert!(matches!(second, Err(CassieError::Codec(_))), "{second:?}");
}

#[test]
fn should_read_wide_rows_singly_inside_a_budget_that_fits_one() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let text = "wide ".repeat(400);
    let midge = fixture(CollectionStorageMode::RowStore, 12, &text);
    let roomy = TestRequest::default();
    let one = cursor(&midge)
        .next_accounted_document(&midge, &roomy.context())
        .expect("row")
        .map(|row| row.accounted_bytes());
    let tight = TestRequest::with_budget(5 * one.expect("wide row bytes") / 2);
    let mut source = cursor(&midge);

    // Act
    let rows: Vec<_> = std::iter::from_fn(|| take(&mut source, &midge, &tight)).collect();

    // Assert
    assert_eq!(rows, expected(0..12, &text));
}

#[test]
fn should_continue_typed_lanes_after_rows_read_ahead() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let midge = fixture(CollectionStorageMode::RowStore, 30, "row ");
    let owner = TestRequest::default();
    let mut source = midge
        .open_row_cursor(
            TABLE,
            RowDecode::ProjectedHistorical(vec!["label".to_owned()]),
        )
        .expect("open")
        .expect("cursor");

    // Act
    let singles: Vec<_> = (0..3)
        .filter_map(|_| take(&mut source, &midge, &owner))
        .collect();
    let lanes = source
        .try_next_lanes(&midge, 256, &owner.context())
        .expect("lanes")
        .expect("proven text lane");

    // Assert
    assert_eq!(singles, expected(0..3, "row "));
    assert_eq!(lanes.rows(), 27);
}
