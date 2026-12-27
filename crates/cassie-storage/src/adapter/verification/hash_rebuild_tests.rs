//! A rebuild after a write stores only the hashes that the write changed.

use cassie_core::types::{DataType, FieldSchema, Schema};

use super::{Midge, RangeHashRecord, RowHashRecord};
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
