//! Admission and cancellation at the native conversion scan boundary.

use std::cell::RefCell;

use super::{CassieError, CollectionStorageMode, Midge};
use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{RawStorageEntry, StorageFamily};
use crate::catalog::CollectionMeta;
use cassie_core::types::{DataType, FieldSchema, Schema};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ScanCounts {
    yielded: usize,
    copied: usize,
}

struct Observation {
    prefix: Vec<u8>,
    counts: ScanCounts,
}

thread_local! {
    static SCAN_OBSERVATION: RefCell<Option<Observation>> = const { RefCell::new(None) };
}

struct ScanGuard;

impl ScanGuard {
    fn new(prefix: Vec<u8>) -> Self {
        SCAN_OBSERVATION.with(|slot| {
            let previous = slot.borrow_mut().replace(Observation {
                prefix,
                counts: ScanCounts::default(),
            });
            assert!(
                previous.is_none(),
                "conversion scan observers must not nest"
            );
        });
        Self
    }
}

impl Drop for ScanGuard {
    fn drop(&mut self) {
        SCAN_OBSERVATION.with(|slot| {
            slot.borrow_mut().take();
        });
    }
}

pub(super) fn observe_yield(key: &[u8]) {
    observe(key, false);
}

pub(super) fn observe_copy(key: &[u8]) {
    observe(key, true);
}

fn observe(key: &[u8], copied: bool) {
    SCAN_OBSERVATION.with(|slot| {
        if let Some(observation) = slot.borrow_mut().as_mut() {
            if key.starts_with(&observation.prefix) {
                if copied {
                    observation.counts.copied += 1;
                } else {
                    observation.counts.yielded += 1;
                }
            }
        }
    });
}

fn scan_counts() -> ScanCounts {
    SCAN_OBSERVATION.with(|slot| slot.borrow().as_ref().expect("owned observer").counts)
}

struct Fixture {
    midge: Midge,
    relation_id: u64,
}

impl Fixture {
    fn new(mode: CollectionStorageMode, live_rows: bool) -> Self {
        let midge = Midge::new_in_memory("postgres").expect("memory storage");
        let schema = Schema {
            fields: vec![FieldSchema {
                name: "body".to_owned(),
                data_type: DataType::Text,
                nullable: true,
            }],
        };
        let relation_id = midge
            .create_collection_with_meta(
                "conversion_admission",
                &schema,
                &CollectionMeta::new_with_storage_mode("conversion_admission", None, mode),
            )
            .expect("collection");
        for id in ["a", "b", "c"] {
            midge
                .put_document(
                    "conversion_admission",
                    Some(id.to_owned()),
                    serde_json::json!({"body": id}),
                )
                .expect("seed row");
            if !live_rows {
                assert!(midge
                    .delete_document("conversion_admission", id)
                    .expect("retain a real deleted marker"));
            }
        }
        Self { midge, relation_id }
    }

    fn entries(&self, prefix: &[u8]) -> Vec<RawStorageEntry> {
        self.midge
            .raw_scan_prefix(StorageFamily::Data, prefix)
            .expect("source entries")
    }

    fn assert_mode(&self, expected: CollectionStorageMode) {
        assert_eq!(
            self.midge
                .collection_metadata("conversion_admission")
                .expect("metadata read")
                .expect("collection metadata")
                .storage_mode,
            expected
        );
    }
}

fn tiny_controls() -> TestRequest {
    TestRequest::with_budget(1)
}

#[test]
fn should_admit_row_source_entries_before_copying_or_advancing_conversion() {
    // Arrange
    let fixture = Fixture::new(CollectionStorageMode::RowStore, true);
    let prefix = Midge::row_prefix(fixture.relation_id);
    let before = fixture.entries(&prefix);
    let _guard = ScanGuard::new(prefix.clone());
    let controls = tiny_controls();

    // Act
    let result = fixture.midge.convert_collection_storage_mode(
        "conversion_admission",
        CollectionStorageMode::ColumnStore,
        &mut |bytes| controls.context().reserve_query_memory(bytes).map(drop),
    );

    // Assert
    assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
    assert_eq!(
        scan_counts(),
        ScanCounts {
            yielded: 1,
            copied: 0
        }
    );
    fixture.assert_mode(CollectionStorageMode::RowStore);
    assert_eq!(fixture.entries(&prefix), before);
}

#[test]
fn should_admit_column_markers_before_copying_or_advancing_conversion() {
    // Arrange
    let fixture = Fixture::new(CollectionStorageMode::ColumnStore, true);
    let prefix = Midge::column_store_row_prefix(fixture.relation_id);
    let before = fixture.entries(&Midge::column_store_collection_prefix(fixture.relation_id));
    let _guard = ScanGuard::new(prefix);
    let controls = tiny_controls();

    // Act
    let result = fixture.midge.convert_collection_storage_mode(
        "conversion_admission",
        CollectionStorageMode::RowStore,
        &mut |bytes| controls.context().reserve_query_memory(bytes).map(drop),
    );

    // Assert
    assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
    assert_eq!(
        scan_counts(),
        ScanCounts {
            yielded: 1,
            copied: 0
        }
    );
    fixture.assert_mode(CollectionStorageMode::ColumnStore);
    assert_eq!(
        fixture.entries(&Midge::column_store_collection_prefix(fixture.relation_id)),
        before
    );
}

#[test]
fn should_admit_deleted_column_cleanup_before_copying_or_removing_residue() {
    // Arrange
    let fixture = Fixture::new(CollectionStorageMode::ColumnStore, false);
    let prefix = Midge::column_store_collection_prefix(fixture.relation_id);
    let before = fixture.entries(&prefix);
    let _guard = ScanGuard::new(prefix.clone());
    let controls = tiny_controls();

    // Act
    let result = fixture.midge.convert_collection_storage_mode(
        "conversion_admission",
        CollectionStorageMode::RowStore,
        &mut |bytes| controls.context().reserve_query_memory(bytes).map(drop),
    );

    // Assert
    assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
    assert_eq!(
        scan_counts(),
        ScanCounts {
            yielded: 1,
            copied: 0
        }
    );
    fixture.assert_mode(CollectionStorageMode::ColumnStore);
    assert_eq!(fixture.entries(&prefix), before);
}

#[test]
fn should_cancel_deleted_column_cleanup_before_copying_or_removing_residue() {
    // Arrange
    let fixture = Fixture::new(CollectionStorageMode::ColumnStore, false);
    let prefix = Midge::column_store_collection_prefix(fixture.relation_id);
    let before = fixture.entries(&prefix);
    let _guard = ScanGuard::new(prefix.clone());

    // Act
    let result = fixture.midge.convert_collection_storage_mode(
        "conversion_admission",
        CollectionStorageMode::RowStore,
        &mut |_| {
            if scan_counts().yielded == 0 {
                Ok(())
            } else {
                Err(CassieError::QueryCanceled)
            }
        },
    );

    // Assert
    assert!(matches!(result, Err(CassieError::QueryCanceled)));
    assert_eq!(
        scan_counts(),
        ScanCounts {
            yielded: 1,
            copied: 0
        }
    );
    fixture.assert_mode(CollectionStorageMode::ColumnStore);
    assert_eq!(fixture.entries(&prefix), before);
}

#[test]
fn should_reject_forbidden_row_authority_before_converting_columns_to_rows() {
    // Arrange
    let fixture = Fixture::new(CollectionStorageMode::ColumnStore, true);
    let foreign_key = Midge::row_key(fixture.relation_id, "foreign");
    fixture
        .midge
        .raw_put(
            StorageFamily::Data,
            &foreign_key,
            b"forbidden-row-authority",
        )
        .expect("plant foreign row key");

    // Act
    let result = fixture.midge.convert_collection_storage_mode(
        "conversion_admission",
        CollectionStorageMode::RowStore,
        &mut |_| Ok(()),
    );

    // Assert
    assert!(matches!(
        result,
        Err(CassieError::Diagnostic {
            sql_state: "XX001",
            ..
        })
    ));
    fixture.assert_mode(CollectionStorageMode::ColumnStore);
    assert!(fixture
        .midge
        .raw_get(StorageFamily::Data, &foreign_key)
        .expect("foreign key remains on failed conversion")
        .is_some());
}

#[test]
fn should_reject_a_malformed_deleted_key_before_conversion_publication() {
    // Arrange
    let fixture = Fixture::new(CollectionStorageMode::ColumnStore, true);
    let mut malformed = Midge::column_store_deleted_prefix(fixture.relation_id);
    malformed.push(0xff);
    fixture
        .midge
        .raw_put(StorageFamily::Data, &malformed, &1_u64.to_be_bytes())
        .expect("plant malformed deleted key");

    // Act
    let result = fixture.midge.convert_collection_storage_mode(
        "conversion_admission",
        CollectionStorageMode::RowStore,
        &mut |_| Ok(()),
    );

    // Assert
    assert!(matches!(
        result,
        Err(CassieError::Diagnostic {
            sql_state: "XX001",
            ..
        })
    ));
    fixture.assert_mode(CollectionStorageMode::ColumnStore);
    assert!(fixture
        .midge
        .raw_get(StorageFamily::Data, &malformed)
        .expect("malformed deleted key remains after rejection")
        .is_some());
}

/// A row can omit a field that a column table stores as NULL, and the hash of
/// a row tells the two apart.
#[test]
fn should_refresh_the_row_hashes_of_a_converted_table() {
    // Arrange
    let digests = |midge: &Midge| {
        let rows = midge.list_row_hashes("conversion_admission").unwrap();
        rows.into_iter()
            .map(|row| (row.row_id, row.digest))
            .collect::<Vec<_>>()
    };
    let mut results = Vec::new();

    for (source, target) in [
        (
            CollectionStorageMode::RowStore,
            CollectionStorageMode::ColumnStore,
        ),
        (
            CollectionStorageMode::ColumnStore,
            CollectionStorageMode::RowStore,
        ),
    ] {
        let fixture = Fixture::new(source, true);
        let midge = &fixture.midge;
        midge
            .put_document(
                "conversion_admission",
                Some("d".to_owned()),
                serde_json::json!({}),
            )
            .unwrap();

        // Act
        midge
            .convert_collection_storage_mode("conversion_admission", target, &mut |_| Ok(()))
            .unwrap();

        let stored = digests(midge);
        let pending = midge
            .has_projection_hash_maintenance_debt("conversion_admission")
            .unwrap();
        midge
            .rebuild_projection_hashes("conversion_admission")
            .unwrap();
        results.push((stored, digests(midge), pending));
    }

    // Assert
    for (stored, rebuilt, pending) in results {
        assert_eq!(stored, rebuilt);
        assert!(!pending);
    }
}
