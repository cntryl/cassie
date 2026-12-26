use super::*;
/// Too small for every row of the table at once, large enough to filter them
/// one at a time.
pub(super) const UNUSED_INDEX_BUDGET: usize = 128 * 1024;

/// An amount table of 2,000 rows whose column index a restore from an earlier
/// version left unused.
pub(super) fn unused_index_fixture(table: &str) -> AmountFixture {
    let fixture = amount_fixture_with_rows(table, 2_000);
    let (key, metadata) = metadata_entry(&fixture);
    let mut raw =
        encode_column_batch_manifest_for_test(&metadata).expect("encode current manifest");
    raw[6..8].copy_from_slice(&1_u16.to_le_bytes());
    write_raw_value(&fixture, key, resign_manifest(raw));
    fixture
}

pub(super) fn amount_fixture_with_rows(table: &str, rows: usize) -> AmountFixture {
    let path = data_dir(table);
    let cassie = support::new_in_memory_cassie().expect("create Cassie");
    let session = cassie.create_session("tester", None);
    let index_name = format!("{table}_column_idx");
    for statement in [
        format!("CREATE TABLE {table} (amount BIGINT)"),
        format!("INSERT INTO {table} SELECT i FROM generate_series(1, {rows}) AS g(i)"),
        format!("CREATE INDEX {index_name} ON {table} USING column (amount)"),
    ] {
        cassie
            .execute_sql(&session, &statement, vec![])
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }
    let collection = canonical_test_collection(&cassie, table);
    let index = canonical_test_index(&cassie, &collection, &index_name);
    AmountFixture {
        path,
        cassie,
        session,
        collection,
        index,
    }
}

pub(super) fn amounts_within_budget(fixture: &AmountFixture, sql: &str) -> Vec<i64> {
    let limits = cassie::config::CassieRuntimeLimits {
        query_memory_budget_bytes: UNUSED_INDEX_BUDGET,
        ..cassie::config::CassieRuntimeLimits::default()
    };
    let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
        &limits,
        std::time::Instant::now(),
    );
    fixture
        .cassie
        .execute_sql_with_controls(
            &fixture.session,
            sql,
            vec![],
            cassie_runtime::cache::ExecutionMode::SimpleQuery,
            &controls,
        )
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows()
        .iter()
        .map(|row| match row.first() {
            Some(Value::Int64(amount)) => *amount,
            other => panic!("expected an amount, got {other:?}"),
        })
        .collect()
}

#[test]
fn should_filter_rows_one_at_a_time_while_a_column_index_is_unused() {
    // Arrange
    let table = "column_batch_unused_index";
    let fixture = unused_index_fixture(table);
    let select = format!("SELECT amount FROM {table} WHERE");

    // Act
    let first = amounts_within_budget(
        &fixture,
        &format!("{select} amount > 100 ORDER BY amount LIMIT 3"),
    );
    let last = amounts_within_budget(
        &fixture,
        &format!("{select} amount > 1997 ORDER BY amount DESC"),
    );
    let unordered = amounts_within_budget(&fixture, &format!("{select} amount > 1997"));

    // Assert
    assert_eq!(first, vec![101, 102, 103]);
    assert_eq!(last, vec![2000, 1999, 1998]);
    assert_eq!(unordered.len(), 3, "{unordered:?}");
    let metrics = fixture.cassie.metrics();
    assert_eq!(metrics["column_batches"]["scans"], 0);
    assert_eq!(metrics["column_batches"]["fallback_scans"], 3);
    assert_eq!(
        metrics["column_batches"]["last_fallback_reason"],
        "summary_format_mismatch"
    );
    let _ = std::fs::remove_dir_all(&fixture.path);
}

#[test]
fn should_keep_reading_a_current_column_index_for_a_range() {
    // Arrange
    let table = "column_batch_current_index";
    let fixture = amount_fixture_with_rows(table, 200);

    // Act
    let amounts = amounts_within_budget(
        &fixture,
        &format!("SELECT amount FROM {table} WHERE amount > 197 ORDER BY amount"),
    );

    // Assert
    assert_eq!(amounts, vec![198, 199, 200]);
    let metrics = fixture.cassie.metrics();
    assert_eq!(metrics["column_batches"]["scans"], 1);
    assert_eq!(metrics["column_batches"]["fallback_scans"], 0);
    let _ = std::fs::remove_dir_all(&fixture.path);
}
