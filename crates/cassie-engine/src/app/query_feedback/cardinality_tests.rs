use crate::app::Cassie;
use crate::catalog::Catalog;
use crate::config::CassieRuntimeConfig;
use crate::types::Value;
use cassie_core::catalog::storage_metadata::CollectionCardinalityStats;

/// Refs #2068.
#[test]
fn should_avoid_cloning_unrelated_cardinality_during_table_writes() {
    // Arrange
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("root", None);
    let execute = |sql: &str| cassie.execute_sql(&session, sql, vec![]).unwrap();
    execute("CREATE TABLE target (id INT PRIMARY KEY, v INT NOT NULL)");
    execute("CREATE TABLE unrelated (id INT PRIMARY KEY)");
    let stats = cassie.catalog.cardinality_snapshot();
    let target = cassie.midge.canonical_collection_name("target");
    let unrelated = cassie.midge.canonical_collection_name("unrelated");
    assert!(stats[&target].hydrated);
    assert!(stats[&unrelated].hydrated);
    let before = Catalog::cardinality_snapshot_entries_for_diagnostics();

    // Act
    let inserted = execute("INSERT INTO target VALUES (1, 10) RETURNING v");
    let selected =
        execute("INSERT INTO target SELECT i, 20 FROM generate_series(2, 2) AS g(i) RETURNING v");
    let updated = execute("UPDATE target SET v = v + 1 WHERE id = 1 RETURNING v");
    let deleted = execute("DELETE FROM target WHERE id = 2 RETURNING v");
    let copied = Catalog::cardinality_snapshot_entries_for_diagnostics() - before;

    // Assert
    assert_eq!(inserted.rows(), [[Value::Int64(10)]]);
    assert_eq!(selected.rows(), [[Value::Int64(20)]]);
    assert_eq!(updated.rows(), [[Value::Int64(11)]]);
    assert_eq!(deleted.rows(), [[Value::Int64(20)]]);
    assert_eq!(copied, 0, "writes must not copy a whole statistics map");
}

/// Refs #2068.
#[test]
fn should_compile_write_feedback_from_the_current_table_statistics() {
    // Arrange
    let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE target (id INT PRIMARY KEY, v INT)",
            vec![],
        )
        .unwrap();
    let table = cassie.midge.canonical_collection_name("target");
    let sql = "UPDATE target SET v = 1 WHERE id = 1";
    let cost = |rows| {
        cassie.catalog.hydrate_cardinality_stats(
            &table,
            CollectionCardinalityStats {
                row_count: rows,
                ..CollectionCardinalityStats::default()
            },
        );
        let parsed = cassie
            .parse_statement_for_session(Some(&session), sql)
            .unwrap();
        let plan = cassie
            .compile_physical_plan(parsed, Some(&session), None)
            .unwrap();
        assert!(plan.logical.command.is_some());
        plan.operator_feedback.base_selected_cost
    };

    // Act
    let small = cost(10);
    let large = cost(1_000);

    // Assert
    assert_eq!((small, large), (10, 1_000));
}
