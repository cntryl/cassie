//! What one write costs in a vector index.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie_storage::adapter::StorageFamily;
use cntryl_midge::{TransactionMode, WriteOptions};

/// Written into a stored membership entry, whose value Cassie leaves empty.
const UNTOUCHED: &[u8] = b"untouched";

fn ivfflat_table() -> SqlFixture {
    sql_fixture(
        "ivfflat-write-cost",
        &[
            "CREATE TABLE t (id INT PRIMARY KEY, label TEXT, e VECTOR(2))",
            "INSERT INTO t VALUES (1, 'a', '[1,0]'), (2, 'b', '[0,1]'), (3, 'c', '[1,1]')",
            "CREATE INDEX t_e ON t USING ivfflat (e vector_l2_ops) WITH (lists = 1)",
        ],
    )
}

/// The first stored membership entry of the index, as key and value.
fn first_membership(fixture: &SqlFixture) -> (Vec<u8>, Vec<u8>) {
    let collection = crate::support_sql::canonical_test_collection(&fixture.cassie, "t");
    let prefix = fixture
        .cassie
        .midge
        .ivfflat_membership_prefix_for_diagnostics(&collection, "e")
        .expect("membership prefix");
    fixture
        .cassie
        .midge
        .raw_scan_prefix(StorageFamily::Data, &prefix)
        .expect("membership scan")
        .into_iter()
        .next()
        .expect("stored membership")
}

/// Marks one entry, so that a later rewrite of it shows.
fn mark_membership(fixture: &SqlFixture) -> Vec<u8> {
    let (key, _) = first_membership(fixture);
    let mut transaction = fixture
        .cassie
        .midge
        .data_tx(TransactionMode::ReadWrite)
        .expect("storage transaction");
    transaction
        .put(key.clone(), UNTOUCHED.to_vec(), None)
        .expect("mark the entry");
    transaction
        .commit(WriteOptions::sync())
        .expect("commit the mark");
    key
}

/// Refs #2043.
#[test]
fn should_leave_an_ivfflat_index_alone_when_no_vector_changed() {
    // Arrange
    let fixture = ivfflat_table();
    let key = mark_membership(&fixture);

    // Act
    let _ = fixture.rows("UPDATE t SET label = 'z' WHERE id = 3");

    // Assert
    assert_eq!(first_membership(&fixture), (key, UNTOUCHED.to_vec()));
}

/// Refs #2043. The entries of the other rows are not written again.
#[test]
fn should_add_a_row_to_an_ivfflat_index_without_rewriting_the_others() {
    // Arrange
    let fixture = ivfflat_table();
    let key = mark_membership(&fixture);

    // Act
    let _ = fixture.rows("INSERT INTO t VALUES (4, 'd', '[2,2]')");

    // Assert
    assert_eq!(first_membership(&fixture), (key, UNTOUCHED.to_vec()));
}

fn vectors(ids: std::ops::Range<u32>) -> String {
    let rows = ids
        .map(|id| format!("({id}, '[{id},{},1]')", id * 7 % 11))
        .collect::<Vec<_>>()
        .join(", ");
    format!("INSERT INTO t VALUES {rows}")
}

/// Index rebuilds that writes caused, after `added` rows join 1,000 rows.
fn rebuilds_for_a_batch(added: u32) -> u64 {
    let stored = vectors(0..1_000);
    let fixture = sql_fixture(
        "hnsw-batch-cost",
        &[
            "CREATE TABLE t (id INT PRIMARY KEY, e VECTOR(3))",
            &stored,
            "CREATE INDEX t_e ON t USING hnsw (e vector_l2_ops)",
        ],
    );
    let rebuilds = || {
        let vector = &fixture.cassie.metrics()["vector"];
        [
            "index_maintenance_full_rebuilds_total",
            "index_maintenance_deferred_rebuilds_total",
        ]
        .map(|name| vector[name].as_u64().expect("maintenance counter"))
        .iter()
        .sum::<u64>()
    };
    let before = rebuilds();
    let _ = fixture.rows(&vectors(1_000..1_000 + added));
    rebuilds() - before
}

/// Refs #2044.
#[test]
fn should_add_a_batch_above_128_rows_to_a_large_hnsw_index_without_a_rebuild() {
    // Arrange
    let batches = [128, 129];

    // Act
    let rebuilds = batches.map(rebuilds_for_a_batch);

    // Assert
    assert_eq!(rebuilds, [0, 0], "rebuilds for 128 and for 129 rows");
}
