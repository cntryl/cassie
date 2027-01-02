//! Column indexes of a database that was restored from an image.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{with_wire_fixture, WireFixture};
use cassie::app::Cassie;
use cassie::types::Value;
use cntryl_midge::{TransactionMode, WriteOptions};
use sha2::{Digest, Sha256};

const FILTER: &str = "SELECT amount FROM amounts WHERE amount > 1998 ORDER BY amount";

/// What a filter on the indexed column shows directly after a restore.
struct Restored {
    rows: Vec<Vec<Value>>,
    /// Entries of `pg_maintenance_debt`.
    debt: usize,
    scans: Option<u64>,
    /// Why the filter did not use the index.
    fallback: String,
}

/// Stores the summaries of the column index in `shop` as version 1, which this
/// version does not read.
fn make_the_column_index_old(cassie: &Cassie) {
    let entries = cassie.midge.raw_scan_prefix_database("shop", b"");
    let (key, mut raw) = entries
        .expect("scan the database")
        .into_iter()
        .find(|(_, raw)| raw.starts_with(b"CBM1"))
        .expect("manifest of the column index");
    raw[6..8].copy_from_slice(&1_u16.to_le_bytes());
    raw.truncate(raw.len() - 32);
    let checksum = Sha256::digest(&raw);
    raw.extend_from_slice(&checksum);
    let mut tx = cassie
        .midge
        .database_tx("shop", TransactionMode::ReadWrite)
        .expect("open a transaction");
    tx.put(key, raw, None).expect("write the old manifest");
    tx.commit(WriteOptions::strict())
        .expect("commit the manifest");
}

fn execute(cassie: &Cassie, database: &str, sql: &str) -> Vec<Vec<Value>> {
    let session = cassie.create_session("root", Some(database.to_owned()));
    cassie
        .execute_sql(&session, sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows()
        .to_vec()
}

/// Returns the image of the database `shop`, whose table has a column index
/// that `change` was applied to.
fn back_up(change: fn(&Cassie)) -> Vec<Vec<u8>> {
    with_wire_fixture(|fixture: WireFixture| async move {
        execute(&fixture.cassie, "postgres", "CREATE DATABASE shop");
        for sql in [
            "CREATE TABLE amounts (id INT PRIMARY KEY, amount BIGINT)",
            "INSERT INTO amounts SELECT i, i FROM generate_series(1, 2000) AS g(i)",
            "CREATE INDEX amounts_column ON amounts USING column (amount)",
        ] {
            execute(&fixture.cassie, "shop", sql);
        }
        change(&fixture.cassie);
        let mut session = fixture.connect().await;
        let backup = session.frames("BACKUP DATABASE shop TO STDOUT").await;
        assert_eq!(wire::error_code(&backup), None, "back up");
        backup
            .into_iter()
            .filter_map(|(tag, data)| (tag == b'd').then_some(data))
            .collect()
    })
}

/// Restores `image` as the database `target` of a new server and filters the
/// table there.
fn restore_as(target: &'static str, image: Vec<Vec<u8>>) -> Restored {
    with_wire_fixture(|fixture: WireFixture| async move {
        let restore = format!("RESTORE DATABASE {target} FROM STDIN");
        let mut frames = vec![wire::simple_query_frame(&restore)];
        frames.extend(image.iter().map(|data| wire::copy_data_frame(data)));
        frames.push(wire::copy_done_frame());
        let answer = fixture.connect().await.exchange(frames).await;
        assert_eq!(wire::error_code(&answer), None, "restore");

        let debt = "SELECT artifact FROM pg_catalog.pg_maintenance_debt";
        let debt = execute(&fixture.cassie, target, debt).len();
        let rows = execute(&fixture.cassie, target, FILTER);
        let batches = &fixture.cassie.metrics()["column_batches"];
        Restored {
            rows,
            debt,
            scans: batches["scans"].as_u64(),
            fallback: batches["last_fallback_reason"].to_string(),
        }
    })
}

fn assert_used_or_listed(restored: &Restored) {
    assert_eq!(
        restored.rows,
        [[Value::Int64(1999)], [Value::Int64(2000)]],
        "rows of the filter"
    );
    assert!(
        restored.scans == Some(1) || restored.debt > 0,
        "the index is neither used nor listed as maintenance debt: {}",
        restored.fallback
    );
}

/// Refs #2213.
#[test]
fn should_not_leave_a_column_index_of_an_earlier_version_unused_after_a_restore() {
    // Arrange
    let image = back_up(make_the_column_index_old);

    // Act
    let restored = restore_as("shop", image);

    // Assert
    assert_used_or_listed(&restored);
}

/// Refs #2213.
#[test]
fn should_not_leave_a_column_index_unused_after_a_restore_under_another_name() {
    // Arrange
    let image = back_up(|_| {});

    // Act
    let restored = restore_as("market", image);

    // Assert
    assert_used_or_listed(&restored);
}
