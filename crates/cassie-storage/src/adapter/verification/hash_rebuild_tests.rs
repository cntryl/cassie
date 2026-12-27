//! A rebuild after a write stores only the hashes that the write changed.

use cassie_core::types::{DataType, FieldSchema, Schema};

use super::{Midge, RangeHashRecord, RowHashRecord};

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
