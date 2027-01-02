//! What `verify_projection_integrity` counts for damaged hashes.

use super::storage::{write_root_hash_record_to_tx, write_row_hash_record_to_tx};
use super::Midge;
use cassie_core::types::{DataType, FieldSchema, Schema};

const COLLECTION: &str = "damaged_projection";

fn projection() -> Midge {
    let midge = Midge::new_in_memory("postgres").expect("create Midge");
    let schema = Schema {
        fields: vec![FieldSchema {
            name: "at".to_owned(),
            data_type: DataType::Timestamp,
            nullable: true,
        }],
    };
    midge
        .create_collection(COLLECTION, schema)
        .expect("create projection output collection");
    let rows = ["one", "two"].map(|id| {
        let payload = serde_json::json!({"at": "2026-01-01 05:00:00"});
        (id.to_owned(), payload)
    });
    midge
        .write_fresh_projection_output_rows(COLLECTION, rows.to_vec())
        .expect("write projection rows");
    midge
}

/// Stores a wrong digest for the root and, if asked, for the first row.
fn damage(midge: &Midge, root: bool, row: bool) {
    let collection = midge.canonical_collection_name(COLLECTION);
    let mut tx = midge
        .begin_data_rw_tx_for(&collection)
        .expect("begin write");
    if root {
        let mut record = midge
            .root_hash(COLLECTION)
            .expect("read root")
            .expect("root");
        record.digest = "0".repeat(32);
        write_root_hash_record_to_tx(&mut tx, &record).expect("stage root");
    }
    if row {
        let mut record = midge
            .list_row_hashes(COLLECTION)
            .expect("read row hashes")
            .remove(0);
        record.digest = "0".repeat(32);
        write_row_hash_record_to_tx(&mut tx, &record).expect("stage row hash");
    }
    tx.commit(midge.write_options_buffered())
        .expect("commit damage");
}

/// Refs #2600.
#[test]
fn should_count_each_damaged_hash_once() {
    // Arrange
    let cases = [(false, false), (false, true), (true, false), (true, true)];

    // Act
    let counts = cases.map(|(root, row)| {
        let midge = projection();
        damage(&midge, root, row);
        let collection = midge.canonical_collection_name(COLLECTION);
        midge
            .verify_projection_integrity(&collection, true, false, false)
            .expect("verify projection")
            .mismatch_count
    });

    // Assert
    assert_eq!(counts, [0, 1, 1, 2]);
}

/// The check reads rows and hashes side by side, over more than one range.
/// Refs #2808.
#[test]
fn should_match_hashes_to_rows_when_some_have_no_partner() {
    // Arrange
    let midge = projection();
    let rows = (0..300)
        .map(|id| (format!("row-{id:03}"), serde_json::json!({"at": null})))
        .collect();
    midge
        .write_fresh_projection_output_rows(COLLECTION, rows)
        .expect("write projection rows");
    let collection = midge.canonical_collection_name(COLLECTION);
    midge
        .rebuild_projection_hashes(&collection)
        .expect("hash all rows");
    let check = || {
        let report = midge
            .verify_projection_integrity(&collection, true, false, false)
            .expect("verify projection");
        [
            report.mismatch_count,
            report.missing_count,
            report.stale_count,
        ]
    };
    let intact = check();
    let mut orphan = midge
        .list_row_hashes(COLLECTION)
        .expect("read row hashes")
        .remove(0);

    // Act
    let mut tx = midge
        .begin_data_rw_tx_for(&collection)
        .expect("begin write");
    for id in ["a", "row-100x", "z"] {
        id.clone_into(&mut orphan.row_id);
        write_row_hash_record_to_tx(&mut tx, &orphan).expect("stage orphan");
    }
    tx.delete(Midge::row_hash_key(&collection, "row-200"))
        .expect("stage delete");
    tx.commit(midge.write_options_buffered())
        .expect("commit damage");
    let damaged = check();

    // Assert
    assert_eq!(intact, [0, 0, 0]);
    assert_eq!(damaged, [0, 1, 0]);
}
