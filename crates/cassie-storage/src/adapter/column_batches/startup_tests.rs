//! Startup integrity checks for derived heap column indexes.

use std::collections::BTreeMap;

use cassie_core::types::{DataType, FieldSchema, Schema};
use serde_json::json;

use super::{storage_v1, ColumnBatchRow, IndexKind, IndexMeta, Midge};
use crate::adapter::{ColumnBatchSummaryDecision, StorageFamily};
use crate::column_batch_format_v1::encode_manifest;

struct Fixture {
    midge: Midge,
    index: IndexMeta,
    relation: u64,
    storage: u64,
}

impl Fixture {
    fn new(ids: &[&str]) -> Self {
        let midge = Midge::new_in_memory("postgres").unwrap();
        let collection = midge.canonical_collection_name("startup_rows");
        midge
            .create_collection(
                &collection,
                Schema {
                    fields: vec![FieldSchema {
                        name: "body".into(),
                        data_type: DataType::Text,
                        nullable: false,
                    }],
                },
            )
            .unwrap();
        for id in ids {
            midge
                .put_document(&collection, Some((*id).into()), json!({"body": id}))
                .unwrap();
        }
        let index = IndexMeta {
            definition_semantics_version: 1,
            collection: collection.clone(),
            name: "startup_body".into(),
            field: "body".into(),
            fields: vec!["body".into()],
            expressions: Vec::new(),
            include_fields: Vec::new(),
            predicate: None,
            kind: IndexKind::Column,
            unique: false,
            options: BTreeMap::from([("segment_size".into(), "2".into())]),
        };
        midge.put_index(&index).unwrap();
        let index = midge.get_index(&collection, &index.name).unwrap().unwrap();
        midge.rebuild_column_batches_for_index(&index).unwrap();
        let (relation, storage) = Midge::column_batch_storage_ids(&index).unwrap();
        Self {
            midge,
            index,
            relation,
            storage,
        }
    }

    fn manifest_key(&self) -> Vec<u8> {
        Midge::column_batch_metadata_key(self.relation, self.storage)
    }

    /// The id of the first segment that the manifest names.
    fn first_segment(&self) -> u64 {
        self.midge
            .get_column_batch_metadata(&self.index.collection, &self.index.name)
            .unwrap()
            .unwrap()
            .segments[0]
            .segment_id
    }

    fn rebuilds(&self) -> u64 {
        self.midge.column_batch_operational_metrics()["full_rebuilds"]
            .as_u64()
            .unwrap()
    }

    fn replace_first_segment(&self, revision: u64, rows: &[(&str, &str)]) {
        let mut manifest = self
            .midge
            .get_column_batch_metadata(&self.index.collection, &self.index.name)
            .unwrap()
            .unwrap();
        let segment = &manifest.segments[0];
        let rows = rows
            .iter()
            .map(|(id, value)| ColumnBatchRow {
                row_id: (*id).into(),
                values: BTreeMap::from([("body".into(), json!(value))]),
            })
            .collect::<Vec<_>>();
        let replacement = storage_v1::encode_segment(
            segment.segment_id,
            revision,
            &rows,
            &manifest.fields,
            &self.midge.row_schema(&self.index.collection).unwrap(),
            segment.row_id_end.clone(),
        )
        .unwrap();
        let mut tx = self
            .midge
            .begin_data_rw_tx_for(&self.index.collection)
            .unwrap();
        storage_v1::write_segment(&mut tx, self.relation, self.storage, &replacement).unwrap();
        manifest.segments[0] = replacement.metadata;
        tx.put(
            self.manifest_key(),
            encode_manifest(&manifest).unwrap(),
            None,
        )
        .unwrap();
        tx.commit(self.midge.write_options_buffered()).unwrap();
    }
}

/// Refs #2041.
#[test]
fn should_bound_startup_decoding_given_multiple_segments() {
    // Arrange
    let fixture = Fixture::new(&["a", "b", "c", "d", "e"]);
    let rebuilds = fixture.rebuilds();
    let manifest = fixture
        .midge
        .raw_get(StorageFamily::Data, &fixture.manifest_key())
        .unwrap()
        .unwrap();

    // Act
    fixture.midge.reconcile_column_batch_indexes().unwrap();
    let metrics = fixture.midge.column_batch_operational_metrics();
    let check = &metrics["startup_validation"];

    // Assert
    assert_eq!(fixture.rebuilds(), rebuilds);
    assert_eq!(check["rows_checked"], 5);
    assert_eq!(check["segments_checked"], 3);
    assert_eq!(check["peak_segment_rows"], 2);
    assert_eq!(check["peak_source_rows"], 1);
    assert!(check["workspace_peak_bytes"].as_u64().unwrap() > 0);
    assert!(check["schema_bytes"].as_u64().unwrap() > 0);
    assert!(check["manifest_bytes"].as_u64().unwrap() >= manifest.len() as u64);
}

/// Refs #2041.
#[test]
fn should_accept_an_empty_index_without_rebuilding_it_at_startup() {
    // Arrange
    let fixture = Fixture::new(&[]);
    let rebuilds = fixture.rebuilds();

    // Act
    fixture.midge.reconcile_column_batch_indexes().unwrap();
    let metrics = fixture.midge.column_batch_operational_metrics();

    // Assert
    assert_eq!(fixture.rebuilds(), rebuilds);
    assert_eq!(metrics["startup_validation"]["rows_checked"], 0);
    assert_eq!(metrics["startup_validation"]["segments_checked"], 0);
    assert_eq!(metrics["startup_validation"]["peak_segment_rows"], 0);
    assert_eq!(metrics["startup_validation"]["peak_source_rows"], 0);
}

/// Refs #2041. The replacement has valid chunks, checksums and summaries.
#[test]
fn should_rebuild_a_checksum_valid_segment_that_disagrees_with_the_source() {
    // Arrange
    let fixture = Fixture::new(&["a", "b", "c"]);
    let rebuilds = fixture.rebuilds();
    fixture.replace_first_segment(1, &[("a", "wrong"), ("b", "b")]);
    let before = fixture
        .midge
        .prepare_column_batch_summaries(&fixture.index.collection, &fixture.index, &["body".into()])
        .unwrap();

    // Act
    fixture.midge.reconcile_column_batch_indexes().unwrap();
    let after = fixture
        .midge
        .prepare_column_batch_summaries(&fixture.index.collection, &fixture.index, &["body".into()])
        .unwrap();

    // Assert
    let ColumnBatchSummaryDecision::Ready(before) = before else {
        panic!("the wrong values must have passed the checksum and summary checks");
    };
    let ColumnBatchSummaryDecision::Ready(after) = after else {
        panic!("the rebuilt index must be usable");
    };
    assert_eq!(
        before.segments[0].summaries["body"].max,
        Some("wrong".into())
    );
    assert_eq!(after.segments[0].summaries["body"].max, Some("b".into()));
    assert_eq!(fixture.rebuilds(), rebuilds + 1);
}

/// Refs #2041.
#[test]
fn should_rebuild_when_a_segment_substitutes_or_repeats_a_row_id() {
    // Arrange
    let fixture = Fixture::new(&["a", "b", "c"]);
    let rebuilds = fixture.rebuilds();

    // Act
    for id in ["aa", "a"] {
        fixture.replace_first_segment(1, &[("a", "a"), (id, "b")]);
        fixture.midge.reconcile_column_batch_indexes().unwrap();
    }
    let metadata = fixture
        .midge
        .get_column_batch_metadata(&fixture.index.collection, &fixture.index.name)
        .unwrap()
        .unwrap();

    // Assert
    assert_eq!(fixture.rebuilds(), rebuilds + 2);
    assert_eq!(metadata.source_row_count, 3);
    assert_eq!(metadata.segments[0].row_id_end.as_deref(), Some("c"));
}

/// Refs #2041. The physical edits preserve the generation and manifest.
#[test]
fn should_rebuild_for_missing_or_extra_source_rows_at_the_end_of_the_scan() {
    // Arrange
    let fixture = Fixture::new(&["a", "b", "c"]);
    let rebuilds = fixture.rebuilds();
    let last = Midge::row_key(fixture.relation, "c");
    let raw = fixture
        .midge
        .raw_get(StorageFamily::Data, &last)
        .unwrap()
        .unwrap();

    // Act
    fixture
        .midge
        .raw_delete(StorageFamily::Data, &last)
        .unwrap();
    fixture.midge.reconcile_column_batch_indexes().unwrap();
    let shorter = fixture
        .midge
        .get_column_batch_metadata(&fixture.index.collection, &fixture.index.name)
        .unwrap()
        .unwrap();
    fixture
        .midge
        .raw_put(StorageFamily::Data, &last, &raw)
        .unwrap();
    fixture.midge.reconcile_column_batch_indexes().unwrap();
    let longer = fixture
        .midge
        .get_column_batch_metadata(&fixture.index.collection, &fixture.index.name)
        .unwrap()
        .unwrap();

    // Assert
    assert_eq!(fixture.rebuilds(), rebuilds + 2);
    assert_eq!(shorter.source_row_count, 2);
    assert_eq!(longer.source_row_count, 3);
    assert_eq!(longer.segments[1].row_id_start.as_deref(), Some("c"));
}

/// Refs #2041.
#[test]
fn should_compare_the_visible_rows_given_overlapping_legacy_storage() {
    // Arrange
    let fixture = Fixture::new(&["a", "b", "c"]);
    let rebuilds = fixture.rebuilds();
    let collection = &fixture.index.collection;
    let modern = Midge::row_key(fixture.relation, "b");
    let row = fixture
        .midge
        .raw_get(StorageFamily::Data, &modern)
        .unwrap()
        .unwrap();
    fixture
        .midge
        .raw_put(StorageFamily::Data, &Midge::doc_key(collection, "b"), &row)
        .unwrap();
    fixture
        .midge
        .raw_delete(StorageFamily::Data, &modern)
        .unwrap();
    fixture
        .midge
        .raw_put(
            StorageFamily::Data,
            &Midge::doc_key(collection, "a"),
            &[u8::MAX],
        )
        .unwrap();

    // Act
    fixture.midge.reconcile_column_batch_indexes().unwrap();
    let metrics = fixture.midge.column_batch_operational_metrics();

    // Assert
    assert_eq!(fixture.rebuilds(), rebuilds);
    assert_eq!(metrics["startup_validation"]["rows_checked"], 3);
    assert_eq!(metrics["startup_validation"]["segments_checked"], 2);
}

/// Refs #2041.
#[test]
fn should_remove_an_extra_physical_key_without_touching_a_neighboring_index() {
    // Arrange
    let fixture = Fixture::new(&["a", "b"]);
    let rebuilds = fixture.rebuilds();
    let extra = Midge::column_batch_field_key(
        fixture.relation,
        fixture.storage,
        fixture.first_segment(),
        1,
        "extra",
    );
    let neighbor = Midge::column_batch_field_key(
        fixture.relation,
        fixture.storage + 1,
        fixture.first_segment(),
        1,
        "extra",
    );
    for key in [&extra, &neighbor] {
        fixture
            .midge
            .raw_put(StorageFamily::Data, key, b"extra")
            .unwrap();
    }

    // Act
    fixture.midge.reconcile_column_batch_indexes().unwrap();
    let remaining = fixture.midge.raw_get(StorageFamily::Data, &extra).unwrap();
    let untouched = fixture
        .midge
        .raw_get(StorageFamily::Data, &neighbor)
        .unwrap();

    // Assert
    assert!(remaining.is_none());
    assert_eq!(fixture.rebuilds(), rebuilds + 1);
    assert_eq!(untouched.as_deref(), Some(b"extra".as_slice()));
    assert!(!fixture
        .midge
        .has_column_batch_maintenance_debt(&fixture.index.collection)
        .unwrap());
}

/// Refs #2041. An earlier revision may survive an interrupted cleanup.
#[test]
fn should_remove_an_obsolete_revision_without_rebuilding_the_live_segment() {
    // Arrange
    let fixture = Fixture::new(&["a", "b"]);
    let rebuilds = fixture.rebuilds();
    let obsolete = Midge::column_batch_row_ids_key(
        fixture.relation,
        fixture.storage,
        fixture.first_segment(),
        1,
    );
    let current = Midge::column_batch_row_ids_key(
        fixture.relation,
        fixture.storage,
        fixture.first_segment(),
        2,
    );
    fixture.replace_first_segment(2, &[("a", "a"), ("b", "b")]);

    // Act
    fixture.midge.reconcile_column_batch_indexes().unwrap();
    let older = fixture
        .midge
        .raw_get(StorageFamily::Data, &obsolete)
        .unwrap();
    let newer = fixture
        .midge
        .raw_get(StorageFamily::Data, &current)
        .unwrap();

    // Assert
    assert!(older.is_none());
    assert!(newer.is_some());
    assert_eq!(fixture.rebuilds(), rebuilds);
}

/// Refs #2041.
#[test]
fn should_bound_obsolete_cleanup_to_one_key_page_after_interrupted_publication() {
    // Arrange
    let fixture = Fixture::new(&["a", "b"]);
    let rebuilds = fixture.rebuilds();
    fixture.replace_first_segment(67, &[("a", "a"), ("b", "b")]);
    let mut tx = fixture
        .midge
        .begin_data_rw_tx_for(&fixture.index.collection)
        .unwrap();
    for revision in 2..67 {
        let key = Midge::column_batch_row_ids_key(
            fixture.relation,
            fixture.storage,
            fixture.first_segment(),
            revision,
        );
        tx.put(key, b"obsolete".to_vec(), None).unwrap();
    }
    tx.commit(fixture.midge.write_options_buffered()).unwrap();

    // Act
    fixture.midge.reconcile_column_batch_indexes().unwrap();
    let metrics = fixture.midge.column_batch_operational_metrics();
    let last = Midge::column_batch_row_ids_key(
        fixture.relation,
        fixture.storage,
        fixture.first_segment(),
        66,
    );
    let current = Midge::column_batch_row_ids_key(
        fixture.relation,
        fixture.storage,
        fixture.first_segment(),
        67,
    );

    // Assert
    assert_eq!(fixture.rebuilds(), rebuilds);
    assert_eq!(metrics["startup_validation"]["peak_cleanup_keys"], 64);
    assert_eq!(metrics["orphan_revisions_cleaned"], 67);
    assert!(fixture
        .midge
        .raw_get(StorageFamily::Data, &last)
        .unwrap()
        .is_none());
    assert!(fixture
        .midge
        .raw_get(StorageFamily::Data, &current)
        .unwrap()
        .is_some());
}

/// Refs #2041.
#[test]
fn should_leave_an_index_unused_when_its_collection_identity_changed() {
    // Arrange
    let fixture = Fixture::new(&["a", "b"]);
    let rebuilds = fixture.rebuilds();
    let collection = &fixture.index.collection;
    let mut metadata = fixture
        .midge
        .collection_metadata(collection)
        .unwrap()
        .unwrap();
    metadata.storage_id = fixture.relation + 1;
    let key = crate::adapter::key_encoding::collection_metadata_key(collection);
    fixture
        .midge
        .raw_put(
            StorageFamily::Data,
            &key,
            &serde_json::to_vec(&metadata).unwrap(),
        )
        .unwrap();

    // Act
    fixture.midge.reconcile_column_batch_indexes().unwrap();
    let unused = fixture
        .midge
        .unused_column_index_reason(&fixture.index)
        .unwrap();
    let metrics = fixture.midge.column_batch_operational_metrics();

    // Assert
    assert!(matches!(
        unused,
        Some(super::ColumnBatchScanFallbackReason::MaintenancePending)
    ));
    assert_eq!(metrics["startup_validation"]["rows_checked"], 0);
    assert_eq!(fixture.rebuilds(), rebuilds);
}

/// Refs #2041.
#[test]
fn should_leave_a_column_index_unused_if_the_authoritative_row_cannot_be_repaired() {
    // Arrange
    let fixture = Fixture::new(&["a", "b"]);
    fixture
        .midge
        .raw_put(
            StorageFamily::Data,
            &Midge::row_key(fixture.relation, "b"),
            b"bad",
        )
        .unwrap();

    // Act
    let startup = fixture.midge.reconcile_column_batch_indexes();
    let unused = fixture
        .midge
        .unused_column_index_reason(&fixture.index)
        .unwrap();

    // Assert
    assert!(startup.is_ok());
    assert!(matches!(
        unused,
        Some(super::ColumnBatchScanFallbackReason::MaintenancePending)
    ));
    assert!(fixture
        .midge
        .has_column_batch_maintenance_debt(&fixture.index.collection)
        .unwrap());
}
