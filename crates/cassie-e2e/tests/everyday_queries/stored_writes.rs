//! Writes to rows that local storage has already moved from memory to its files.

use super::fixture::scalar;
use super::support_sql_fixture::{local_sql_fixture_with_config, sql_fixture, SqlFixture};

/// Midge checks a commit against its files within 8 MiB, about 2,000 updated rows.
const ROWS: i64 = 4_000;

fn flushed_items(label: &str) -> SqlFixture {
    let config =
        crate::support_sql::with_test_root_password(cassie::config::CassieRuntimeConfig::default());
    let fixture = local_sql_fixture_with_config(
        label,
        &[
            "CREATE TABLE items (id BIGINT PRIMARY KEY, body TEXT NOT NULL, amount BIGINT NOT NULL)",
            &format!(
                "INSERT INTO items SELECT i, 'body ' || i, i FROM generate_series(1, {ROWS}) AS s(i)"
            ),
        ],
        config,
    );
    fixture
        .cassie
        .midge
        .flush_data_family_for_collection("postgres.public.items")
        .expect("move the rows to files");
    fixture
}

#[test]
fn should_update_every_stored_row() {
    // Arrange
    let fixture = flushed_items("stored-writes-update");

    // Act
    let _ = fixture.rows("UPDATE items SET amount = amount + 1");

    // Assert
    assert_eq!(
        scalar(&fixture, "SELECT sum(amount)::bigint FROM items"),
        ROWS * (ROWS + 1) / 2 + ROWS
    );
}

#[test]
fn should_delete_every_stored_row() {
    // Arrange
    let fixture = flushed_items("stored-writes-delete");

    // Act
    let _ = fixture.rows("DELETE FROM items");

    // Assert
    assert_eq!(scalar(&fixture, "SELECT count(*) FROM items"), 0);
}

#[test]
fn should_replace_every_stored_row_in_one_transaction() {
    // Arrange
    let fixture = flushed_items("stored-writes-transaction");

    // Act
    let _ = fixture.rows("BEGIN");
    let _ = fixture.rows("DELETE FROM items");
    let _ = fixture.rows(&format!(
        "INSERT INTO items SELECT i, 'new', 1 FROM generate_series(1, {ROWS}) AS s(i)"
    ));
    let _ = fixture.rows("COMMIT");

    // Assert
    assert_eq!(
        scalar(&fixture, "SELECT sum(amount)::bigint FROM items"),
        ROWS
    );
}

/// One transaction can hold 64 MiB in local storage, so what a row costs
/// decides how many rows one statement can write.
#[test]
fn should_store_a_small_row_within_512_bytes() {
    // Arrange
    let stored = |rows: i64| {
        let fixture = sql_fixture(
            "stored-writes-row-size",
            &[
                "CREATE TABLE small (id BIGINT PRIMARY KEY, body TEXT NOT NULL)",
                &format!("INSERT INTO small SELECT i, 'v' FROM generate_series(1, {rows}) AS s(i)"),
            ],
        );
        let entries = fixture
            .cassie
            .midge
            .raw_scan_prefix_database("postgres", b"")
            .expect("stored entries");
        entries
            .iter()
            .map(|(key, value)| key.len() + value.len())
            .sum::<usize>()
    };

    // Act
    let bytes_per_row = (stored(200) - stored(100)) / 100;

    // Assert
    assert!(bytes_per_row <= 512, "{bytes_per_row} bytes per row");
}
