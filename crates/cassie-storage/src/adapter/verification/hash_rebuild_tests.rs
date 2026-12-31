//! A rebuild after a write stores only the hashes that the write changed.

use cassie_core::types::{DataType, FieldSchema, Schema};

use super::super::hash_in_commit::{ROWS_READ_IN_TRANSACTION, TABLES_READ};
use super::{Midge, RangeHashRecord, RowHashRecord};
use crate::adapter::projections::ReplayBatchCommit;
use crate::adapter::{DocumentWriteBatchOptions, DocumentWriteOp};
use crate::catalog::{IndexKind, IndexMeta};
use std::collections::BTreeMap;

/// A time no rebuild can compute, so a record that keeps it was not stored again.
const MARK: u64 = 1;

/// 300 rows in two hash ranges, with every stored hash marked by [`MARK`].
fn marked_table() -> (Midge, String) {
    let midge = Midge::new_in_memory("postgres").unwrap();
    let table = midge.canonical_collection_name("items");
    let schema = Schema {
        fields: vec![FieldSchema {
            name: "value".to_owned(),
            data_type: DataType::Text,
            nullable: false,
        }],
    };
    midge.create_collection(&table, schema).unwrap();
    for row in 0..300 {
        put(&midge, &table, row, "old");
    }
    midge.rebuild_projection_hashes(&table).unwrap();
    for row in midge.list_row_hashes(&table).unwrap() {
        store_row(
            &midge,
            &table,
            &RowHashRecord {
                computed_ms: MARK,
                ..row
            },
        );
    }
    for range in midge.list_range_hashes(&table).unwrap() {
        let range = RangeHashRecord {
            computed_ms: MARK,
            ..range
        };
        store(
            &midge,
            &table,
            Midge::range_hash_key(&table, range.range_id),
            serde_json::to_vec(&range).unwrap(),
        );
    }
    (midge, table)
}

fn put(midge: &Midge, table: &str, row: usize, value: &str) {
    midge
        .put_document(
            table,
            Some(format!("{row:03}")),
            serde_json::json!({"value": value}),
        )
        .unwrap();
}

fn store_row(midge: &Midge, table: &str, row: &RowHashRecord) {
    let (key, value) = row.stored_entry().unwrap();
    store(midge, table, key, value);
}

fn store(midge: &Midge, table: &str, key: Vec<u8>, value: Vec<u8>) {
    let mut tx = midge.begin_data_rw_tx_for(table).unwrap();
    tx.put(key, value, None).unwrap();
    tx.commit(midge.write_options_buffered()).unwrap();
}

/// The rows and ranges whose stored hash lost its mark.
fn stored_again(midge: &Midge, table: &str) -> (Vec<String>, Vec<u64>) {
    let rows = midge.list_row_hashes(table).unwrap().into_iter();
    let ranges = midge.list_range_hashes(table).unwrap().into_iter();
    (
        rows.filter(|row| row.computed_ms != MARK)
            .map(|row| row.row_id)
            .collect(),
        ranges
            .filter(|range| range.computed_ms != MARK)
            .map(|range| range.range_id)
            .collect(),
    )
}

/// Refs #2071
#[test]
fn should_store_only_the_hashes_that_an_update_changes() {
    // Arrange
    let (midge, table) = marked_table();

    // Act
    put(&midge, &table, 7, "new");

    // Assert
    assert_eq!(
        stored_again(&midge, &table),
        (vec!["007".to_owned()], vec![0])
    );
}

/// Refs #2071
#[test]
fn should_replace_a_stored_hash_that_does_not_match_its_row() {
    // Arrange
    let (midge, table) = marked_table();
    let mut damaged = midge.list_row_hashes(&table).unwrap().remove(280);
    let digest = std::mem::replace(&mut damaged.digest, "0".repeat(32));
    store_row(&midge, &table, &damaged);

    // Act
    midge.rebuild_projection_hashes(&table).unwrap();

    // Assert
    assert_eq!(midge.list_row_hashes(&table).unwrap()[280].digest, digest);
    assert_eq!(
        stored_again(&midge, &table),
        (vec!["280".to_owned()], vec![])
    );
}

/// Refs #2071
#[test]
fn should_remove_the_range_hash_that_a_smaller_table_no_longer_has() {
    // Arrange
    let (midge, table) = marked_table();

    // Act
    for row in 250..300 {
        midge.delete_document(&table, &format!("{row:03}")).unwrap();
    }

    // Assert
    let ranges = midge.list_range_hashes(&table).unwrap();
    assert_eq!(
        ranges
            .iter()
            .map(|range| range.row_count)
            .collect::<Vec<_>>(),
        [250]
    );
    assert_eq!(midge.list_row_hashes(&table).unwrap().len(), 250);
}

/// Updates one row the way a SQL statement does: the commit first, then its
/// maintenance. Returns the relation.
fn commit_row(midge: &Midge, table: &str, row: usize) -> u64 {
    let mut options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
    options.refresh_after_commit = false;
    let write = DocumentWriteOp::Put {
        id: format!("{row:03}"),
        payload: serde_json::json!({"value": "new"}),
    };
    midge
        .apply_document_write_batch_with_options(table, vec![write], &options)
        .unwrap();
    midge.row_schema(table).unwrap().relation_id
}

/// Refs #1630
#[test]
fn should_remove_the_root_in_the_commit_of_the_rows() {
    // Arrange
    let (midge, table) = marked_table();
    let key = Midge::root_hash_key(&table);
    let stored = || {
        let tx = midge.begin_data_readonly_tx_for(&table).unwrap();
        tx.get(&key).unwrap().is_some()
    };
    let before = stored();

    // Act
    let relation = commit_row(&midge, &table, 7);
    let after_commit = stored();
    let readable = midge.root_hash(&table).unwrap().is_some();
    midge
        .refresh_replayable_sql_maintenance_after_commit(&table, 0, &["007".to_owned()], relation)
        .unwrap();

    // Assert
    assert_eq!([before, after_commit, readable], [true, false, false]);
    assert!(stored());
    assert_eq!(midge.root_hash(&table).unwrap().unwrap().row_count, 300);
    assert_eq!(
        stored_again(&midge, &table),
        (vec!["007".to_owned()], vec![0])
    );
    assert_eq!(midge.list_maintenance_debt().unwrap().len(), 0);
}

/// Refs #1630
#[test]
fn should_record_column_debt_only_for_a_table_that_may_need_it() {
    // Arrange
    let (midge, table) = marked_table();
    let index = IndexMeta {
        definition_semantics_version: 1,
        collection: table.clone(),
        name: "items_columns".to_owned(),
        field: "value".to_owned(),
        fields: vec!["value".to_owned()],
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind: IndexKind::Column,
        unique: false,
        options: BTreeMap::new(),
    };

    // Act
    commit_row(&midge, &table, 1);
    let plain = midge.has_column_batch_maintenance_debt(&table).unwrap();
    midge.put_index(&index).unwrap();
    commit_row(&midge, &table, 2);
    let indexed = midge.has_column_batch_maintenance_debt(&table).unwrap();
    midge.delete_index(&table, "items_columns").unwrap();
    commit_row(&midge, &table, 3);
    let outstanding = midge.has_column_batch_maintenance_debt(&table).unwrap();

    // Assert
    assert_eq!([plain, indexed, outstanding], [false, true, true]);
}

/// The stored hashes without the times at which they were computed.
fn stored_hashes(midge: &Midge, table: &str) -> String {
    let mut rows = midge.list_row_hashes(table).unwrap();
    let mut ranges = midge.list_range_hashes(table).unwrap();
    let mut root = midge.root_hash(table).unwrap();
    for row in &mut rows {
        row.computed_ms = 0;
    }
    for range in &mut ranges {
        range.computed_ms = 0;
    }
    if let Some(root) = &mut root {
        root.computed_ms = 0;
    }
    format!("{rows:#?}\n{ranges:#?}\n{root:#?}")
}

/// Refs #1350
#[test]
fn should_publish_the_hashes_of_a_rebuild_with_every_write() {
    // Arrange
    let write = |id: usize, value: &str| DocumentWriteOp::Put {
        id: format!("{id:03}"),
        payload: serde_json::json!({"value": value}),
    };
    let delete = |id: usize| DocumentWriteOp::Delete {
        id: format!("{id:03}"),
    };
    let (midge, table) = marked_table();
    let options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
    let batches = [
        ("update", vec![write(7, "a")], 300),
        ("same row", vec![write(7, "a"), write(7, "b")], 300),
        (
            "insert between",
            vec![write(900, "a"), write(150, "a")],
            301,
        ),
        ("missing delete", vec![delete(700)], 301),
        ("insert and delete", vec![write(701, "a"), delete(701)], 301),
        ("delete", vec![delete(0), delete(299)], 299),
        ("fill", (0..512).map(|id| write(id, "a")).collect(), 513),
        ("large", vec![write(600, "a")], 514),
        ("shrink", vec![delete(600), delete(900)], 512),
        ("small", vec![write(3, "z")], 512),
        ("empty", (0..512).map(delete).collect(), 0),
        ("again", vec![write(1, "a")], 1),
    ];

    for (name, batch, count) in batches {
        // Act
        midge
            .apply_document_write_batch_with_options(&table, batch, &options)
            .unwrap();
        let published = stored_hashes(&midge, &table);
        let metadata = midge.projection_metadata(&table).unwrap().unwrap().hashes;
        let has_debt = midge.has_projection_hash_maintenance_debt(&table).unwrap();

        // Assert
        assert!(!has_debt, "{name}");
        assert_eq!(metadata.rows.row_count, count, "{name}");
        if count <= 512 {
            let root = midge.rebuild_projection_hashes(&table).unwrap();
            assert_eq!(published, stored_hashes(&midge, &table), "{name}");
            assert_eq!(metadata.root.digest, Some(root.digest), "{name}");
        } else {
            assert!(midge.root_hash(&table).unwrap().is_none(), "{name}");
        }
    }
}

/// Refs #1350
#[test]
fn should_leave_hashes_to_recovery_when_an_earlier_marker_is_unreadable() {
    // Arrange
    let (midge, table) = marked_table();
    let key = Midge::maintenance_debt_key(&table, "projection_hash");
    store(&midge, &table, key.clone(), b"unreadable".to_vec());

    // Act
    put(&midge, &table, 7, "new");

    // Assert
    let tx = midge.begin_data_readonly_tx_for(&table).unwrap();
    assert_eq!(tx.get(&key).unwrap().as_deref(), Some(&b"unreadable"[..]));
    assert!(midge.root_hash(&table).unwrap().is_none());
}

/// The transaction of a write keeps the other writers of its database out.
/// Refs #1350
#[test]
fn should_hash_only_the_written_rows_in_their_transaction() {
    // Arrange
    let (midge, table) = marked_table();
    let options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
    let batch = vec![
        DocumentWriteOp::Put {
            id: "007".to_owned(),
            payload: serde_json::json!({"value": "new"}),
        },
        DocumentWriteOp::Delete {
            id: "008".to_owned(),
        },
    ];
    ROWS_READ_IN_TRANSACTION.set(0);

    // Act
    midge
        .apply_document_write_batch_with_options(&table, batch, &options)
        .unwrap();

    // Assert
    assert_eq!(ROWS_READ_IN_TRANSACTION.get(), 2);
    assert_eq!(midge.root_hash(&table).unwrap().unwrap().row_count, 299);
}

/// Refs #1350
#[test]
fn should_rebuild_the_hashes_when_the_published_row_count_is_wrong() {
    // Arrange
    let (midge, table) = marked_table();
    let mut metadata = midge.projection_metadata(&table).unwrap().unwrap();
    metadata.hashes.rows.row_count = 7;
    midge.put_projection_metadata(&metadata).unwrap();

    // Act
    put(&midge, &table, 300, "new");

    // Assert
    let root = midge.root_hash(&table).unwrap().unwrap();
    let published = midge.projection_metadata(&table).unwrap().unwrap().hashes;
    assert_eq!((root.row_count, published.rows.row_count), (301, 301));
    assert!(!midge.has_projection_hash_maintenance_debt(&table).unwrap());
}

/// Refs #1350
#[test]
fn should_count_the_rows_of_an_unfinished_write_with_the_next_one() {
    // Arrange
    let (midge, table) = marked_table();
    commit_row(&midge, &table, 300);

    // Act
    put(&midge, &table, 301, "new");

    // Assert
    let published = stored_hashes(&midge, &table);
    let metadata = midge.projection_metadata(&table).unwrap().unwrap();
    midge.rebuild_projection_hashes(&table).unwrap();
    assert_eq!(metadata.hashes.rows.row_count, 302);
    assert_eq!(published, stored_hashes(&midge, &table));
}

/// A projector sends a batch again after a lost acknowledgment.
/// Refs #1350
#[test]
fn should_not_read_the_table_for_a_replay_without_new_events() {
    // Arrange
    let (midge, table) = marked_table();
    let mut metadata = midge.projection_metadata(&table).unwrap().unwrap();
    let mut read = Vec::new();

    for new_event_ids in [vec!["event-1".to_owned()], vec![]] {
        let writes = new_event_ids.iter().map(|_| DocumentWriteOp::Put {
            id: "007".to_owned(),
            payload: serde_json::json!({"value": "new"}),
        });
        let replay = ReplayBatchCommit {
            expected_metadata: Some(metadata.clone()),
            metadata: metadata.clone(),
            source_identity: "stream".to_owned(),
            batch_id: "batch".to_owned(),
            observed_events: Vec::new(),
            new_event_ids: new_event_ids.clone(),
        };
        let options = DocumentWriteBatchOptions::for_replay(
            midge.write_options_buffered(),
            replay,
            Vec::new(),
            false,
        );
        TABLES_READ.set(0);

        // Act
        midge
            .apply_document_write_batch_with_options(&table, writes.collect(), &options)
            .unwrap();
        read.push(TABLES_READ.get());
        metadata = midge.projection_metadata(&table).unwrap().unwrap();
    }

    // Assert
    assert_eq!(read, [1, 0]);
    assert_eq!(metadata.hashes.root.row_count, 300);
}
