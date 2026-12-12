use crate::app::{Cassie, CassieSession};
use crate::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use crate::types::Value;

fn fixture() -> (Cassie, CassieSession) {
    fixture_with_access_method("columnar")
}

fn fixture_with_access_method(access_method: &str) -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("bootstrap");
    let session = cassie.create_session("root", None);
    let create_facts = format!(
        "CREATE TABLE projected_facts (
            id INTEGER PRIMARY KEY, product_id INTEGER NOT NULL, amount INTEGER, padding INTEGER
        ) USING {access_method}"
    );
    for sql in [
        create_facts.as_str(),
        "CREATE TABLE projected_products (id INTEGER PRIMARY KEY, category TEXT NOT NULL)",
        "INSERT INTO projected_facts VALUES (1, 10, 20, 55), (2, 10, NULL, 60)",
        "INSERT INTO projected_products VALUES (10, 'tools')",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("seed");
    }
    (cassie, session)
}

#[test]
fn should_read_only_demanded_column_fields_for_an_indexed_join() {
    // Arrange
    let (cassie, session) = fixture();
    let query = "SELECT d.category, SUM(f.amount)
        FROM projected_facts AS f JOIN projected_products AS d ON d.id = f.product_id
        WHERE f.id = 1 GROUP BY d.category ORDER BY d.category";
    let wide_query = query.replace("SUM(f.amount)", "SUM(f.amount), SUM(f.padding)");
    let before = cassie.midge.query_scan_entries_for_diagnostics();

    // Act
    let narrow = cassie.execute_sql(&session, query, vec![]).expect("narrow");
    let after_narrow = cassie.midge.query_scan_entries_for_diagnostics();
    let wide = cassie
        .execute_sql(&session, &wide_query, vec![])
        .expect("wide");
    let after_wide = cassie.midge.query_scan_entries_for_diagnostics();

    // Assert
    assert_eq!(
        narrow.rows(),
        &[vec![Value::String("tools".into()), Value::Int64(20)]]
    );
    assert_eq!(
        wide.rows(),
        &[vec![
            Value::String("tools".into()),
            Value::Int64(20),
            Value::Int64(55)
        ]]
    );
    assert_eq!(
        cassie.runtime.snapshot().joins.last_strategy,
        "indexed_join_chain"
    );
    assert_eq!((after_wide - after_narrow) - (after_narrow - before), 1);
}

#[test]
fn should_preserve_nullable_aggregate_inputs_after_filtering_on_an_unselected_field() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let result = cassie
        .execute_sql(
            &session,
            "SELECT d.category, COUNT(*), COUNT(f.amount)
             FROM projected_facts AS f JOIN projected_products AS d ON d.id = f.product_id
             WHERE f.padding BETWEEN 55 AND 60
             GROUP BY d.category HAVING COUNT(*) > 1 ORDER BY d.category",
            vec![],
        )
        .expect("grouped");

    // Assert
    assert_eq!(
        result.rows(),
        &[vec![
            Value::String("tools".into()),
            Value::Int64(2),
            Value::Int64(1)
        ]]
    );
    assert_eq!(
        cassie.runtime.snapshot().joins.last_strategy,
        "indexed_join_chain"
    );
}

#[test]
fn should_prune_join_fields_when_order_ordinals_reference_projection_aliases() {
    // Arrange
    let (cassie, session) = fixture();
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    let result = cassie
        .execute_sql(
            &session,
            "SELECT d.category, GROUPING(d.category) AS is_total, SUM(f.amount)
             FROM projected_facts AS f JOIN projected_products AS d ON d.id = f.product_id
             WHERE f.padding BETWEEN 55 AND 60
             GROUP BY ROLLUP(d.category) ORDER BY 2, 1 NULLS LAST",
            vec![],
        )
        .expect("rollup");
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    assert_eq!(
        result.rows(),
        &[
            vec![
                Value::String("tools".into()),
                Value::Int64(0),
                Value::Int64(20)
            ],
            vec![Value::Null, Value::Int64(1), Value::Int64(20)]
        ]
    );
    assert_eq!(
        after.collection_scan_fields - before.collection_scan_fields,
        3
    );
}

#[test]
fn should_decode_all_fields_for_an_unanchored_heap_rollup() {
    // Arrange
    let (cassie, session) = fixture_with_access_method("heap");
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    let result = cassie
        .execute_sql(
            &session,
            "SELECT d.category, GROUPING(d.category) AS is_total, SUM(f.amount)
             FROM projected_facts AS f JOIN projected_products AS d ON d.id = f.product_id
             WHERE f.padding BETWEEN 55 AND 60
             GROUP BY ROLLUP(d.category) ORDER BY 2, 1 NULLS LAST",
            vec![],
        )
        .expect("heap rollup");
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    assert_eq!(
        result.rows(),
        &[
            vec![
                Value::String("tools".into()),
                Value::Int64(0),
                Value::Int64(20)
            ],
            vec![Value::Null, Value::Int64(1), Value::Int64(20)]
        ]
    );
    assert_eq!(
        cassie.runtime.snapshot().joins.last_strategy,
        "indexed_join_chain"
    );
    assert_eq!(
        after.collection_scan_fields - before.collection_scan_fields,
        4
    );
}
