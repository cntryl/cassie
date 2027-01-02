//! Restored databases and the unfinished work that their image recorded.

use cassie_storage::adapter::{DocumentWriteBatchOptions, DocumentWriteOp};

use super::publication_tests::{image_of, memory, sql, stage_restore, RESTORED};
use crate::types::Value;

/// Refs #2948
#[test]
fn should_not_restore_an_index_whose_drop_waits_for_a_reader() {
    // Arrange
    let cassie = memory();
    let source = cassie.create_session("root", None);
    for statement in [
        "CREATE TABLE t (id INT, k INT)",
        "INSERT INTO t VALUES (1, 1), (2, 2)",
        "CREATE INDEX i ON t (k)",
    ] {
        sql(&cassie, &source, statement);
    }
    let reader = cassie.begin_schema_epoch_guard_for_diagnostics();
    sql(&cassie, &source, "DROP INDEX i");
    assert_eq!(cassie.midge.pending_schema_cleanups().unwrap().len(), 1);

    // Act
    stage_restore(&cassie, &image_of(&cassie, "postgres"))
        .finish()
        .expect("restore");
    let indexes = cassie.catalog.list_indexes("restored.public.t");
    let restored = cassie.create_session("root", Some(RESTORED.to_owned()));
    let rows = sql(&cassie, &restored, "SELECT id FROM t WHERE k = 1");
    let created = cassie.execute_sql(&restored, "CREATE INDEX i ON t (k)", vec![]);
    let indexed = sql(&cassie, &restored, "SELECT id FROM t WHERE k = 2");
    drop(reader);

    // Assert
    assert_eq!(indexes, []);
    assert_eq!(rows.rows(), [vec![Value::Int64(1)]]);
    created.expect("the name of the dropped index is free");
    assert_eq!(indexed.rows(), [vec![Value::Int64(2)]]);
    assert_eq!(cassie.catalog.list_indexes("restored.public.t").len(), 1);
}

/// Refs #2948
#[test]
fn should_not_restore_a_table_or_view_whose_drop_waits_for_a_reader() {
    // Arrange
    let cassie = memory();
    let source = cassie.create_session("root", None);
    for statement in [
        "CREATE TABLE kept (id INT)",
        "CREATE VIEW dropped_view AS SELECT id FROM kept",
        "CREATE TABLE dropped_table (id INT)",
        "INSERT INTO dropped_table VALUES (1)",
    ] {
        sql(&cassie, &source, statement);
    }
    let reader = cassie.begin_schema_epoch_guard_for_diagnostics();
    sql(&cassie, &source, "DROP VIEW dropped_view");
    // Outside a DDL scope the drop leaves the whole table to the clean-up.
    cassie
        .midge
        .defer_drop_collection(
            "postgres.public.dropped_table",
            cassie.runtime.schema_epoch(),
        )
        .expect("defer the table's drop");
    assert_eq!(cassie.midge.pending_schema_cleanups().unwrap().len(), 2);

    // Act
    stage_restore(&cassie, &image_of(&cassie, "postgres"))
        .finish()
        .expect("restore");
    let table = cassie
        .catalog
        .get_collection("restored.public.dropped_table");
    let view = cassie.catalog.get_view("restored.public.dropped_view");
    let restored = cassie.create_session("root", Some(RESTORED.to_owned()));
    sql(&cassie, &restored, "CREATE TABLE dropped_table (id INT)");
    let rows = sql(&cassie, &restored, "SELECT id FROM dropped_table");
    drop(reader);

    // Assert
    assert!(table.is_none());
    assert!(view.is_none());
    assert_eq!(rows.rows().len(), 0);
    assert!(cassie
        .catalog
        .get_collection("restored.public.kept")
        .is_some());
}

/// Refs #2949
#[test]
fn should_count_the_rows_of_a_restored_table_whose_schema_has_the_name_of_its_database() {
    // Arrange
    let cassie = memory();
    sql(
        &cassie,
        &cassie.create_session("root", None),
        "CREATE DATABASE app",
    );
    let source = cassie.create_session("root", Some("app".to_owned()));
    for statement in [
        "CREATE SCHEMA app",
        "CREATE TABLE app.t (id INT)",
        // Above 512 rows a write adds to the stored count instead of counting anew.
        "INSERT INTO app.t SELECT x FROM generate_series(1, 600) AS s(x)",
    ] {
        sql(&cassie, &source, statement);
    }
    let mut options = DocumentWriteBatchOptions::buffered(cassie.midge.write_options_buffered());
    options.refresh_after_commit = false;
    cassie
        .midge
        .apply_document_write_batch_with_options(
            "app.app.t",
            vec![DocumentWriteOp::Put {
                id: "uncounted".to_owned(),
                payload: serde_json::json!({"id": 601}),
            }],
            &options,
        )
        .expect("a write whose marker stays");
    let generation = cassie.midge.collection_generation("app.app.t").unwrap();

    // Act
    stage_restore(&cassie, &image_of(&cassie, "app"))
        .finish()
        .expect("restore");
    let marked = cassie
        .midge
        .has_projection_hash_maintenance_debt("restored.app.t")
        .unwrap();
    let restored_generation = cassie
        .midge
        .collection_generation("restored.app.t")
        .unwrap();
    let restored = cassie.create_session("root", Some(RESTORED.to_owned()));
    sql(&cassie, &restored, "INSERT INTO app.t VALUES (602)");
    let counted = cassie
        .midge
        .projection_metadata("restored.app.t")
        .unwrap()
        .expect("table metadata");

    // Assert
    assert!(marked);
    assert_eq!(restored_generation, generation);
    assert_eq!(counted.hashes.root.row_count, 602);
}
