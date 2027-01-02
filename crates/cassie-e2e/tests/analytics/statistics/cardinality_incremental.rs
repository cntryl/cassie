#![allow(unused_imports, dead_code)]

use cassie::app::Cassie;
use cassie::catalog::CollectionCardinalityStats;

use super::support_sql as support;

use support::{canonical_test_collection, data_dir, use_local_storage};

fn metric_delta(after: &serde_json::Value, before: &serde_json::Value, key: &str) -> u64 {
    after["cardinality"][key]
        .as_u64()
        .unwrap_or_default()
        .saturating_sub(before["cardinality"][key].as_u64().unwrap_or_default())
}

/// A document write stores its statistics, which counts as a write. A document
/// delete is published as an SQL `DELETE` is, which moves only the row count.
///
/// Refs #2886.
#[test]
fn should_increment_cardinality_for_unindexed_document_write_without_rebuild() {
    // Arrange
    let path = data_dir("incremental_unindexed_cardinality");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(
                &session,
                "CREATE TABLE incremental_docs (title TEXT, body TEXT)",
                vec![],
            )
            .unwrap();
        let collection = canonical_test_collection(&cassie, "incremental_docs");
        let before = cassie.metrics();

        let row_count = || {
            let stats = cassie
                .catalog
                .get_cardinality_stats(&collection)
                .expect("cardinality stats");
            assert!(stats.hydrated);
            stats.row_count
        };
        let ingest = |title: &str| {
            cassie
                .ingest_document(
                    &collection,
                    serde_json::json!({"title": title, "body": "bravo"}),
                )
                .unwrap()
        };

        // Act
        let id = ingest("alpha");
        ingest("beta");
        let after_inserts = cassie.metrics();
        let inserted = row_count();
        cassie::rest::documents::delete(&cassie, &collection, &id).unwrap();
        let after_document_delete = cassie.metrics();
        let left_by_document_delete = row_count();
        cassie
            .execute_sql(
                &session,
                "DELETE FROM incremental_docs WHERE title = 'beta'",
                vec![],
            )
            .unwrap();
        let after_sql_delete = cassie.metrics();
        let left_by_sql_delete = row_count();

        // Assert
        assert_eq!(
            [inserted, left_by_document_delete, left_by_sql_delete],
            [2, 1, 0]
        );
        let changes = |after, before| {
            ["writes", "rebuilds"].map(|metric| metric_delta(after, before, metric))
        };
        assert_eq!(changes(&after_inserts, &before), [2, 0]);
        assert_eq!(changes(&after_document_delete, &after_inserts), [0, 0]);
        assert_eq!(changes(&after_sql_delete, &after_document_delete), [0, 0]);

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_rebuild_cardinality_when_index_membership_changes() {
    // Arrange
    let path = data_dir("indexed_cardinality_rebuild");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(
                &session,
                "CREATE TABLE indexed_docs (title TEXT, body TEXT)",
                vec![],
            )
            .unwrap();
        let collection = canonical_test_collection(&cassie, "indexed_docs");
        cassie
            .execute_sql(
                &session,
                "CREATE INDEX idx_indexed_title ON indexed_docs USING btree (title)",
                vec![],
            )
            .unwrap();
        let before = cassie.metrics();

        // Act
        cassie
            .ingest_document(
                &collection,
                serde_json::json!({"title": "alpha", "body": "bravo"}),
            )
            .unwrap();
        let after = cassie.metrics();

        // Assert
        let stats = cassie
            .catalog
            .get_cardinality_stats(&collection)
            .expect("indexed cardinality stats");
        let index = cassie
            .catalog
            .get_index(&collection, "idx_indexed_title")
            .expect("index metadata");
        assert_eq!(stats.row_count, 1);
        assert_eq!(
            stats.index_cardinality(&CollectionCardinalityStats::scalar_index_key(&index.name)),
            Some(1)
        );
        assert_eq!(metric_delta(&after, &before, "rebuilds"), 1);
        assert_eq!(metric_delta(&after, &before, "writes"), 1);

        let _ = std::fs::remove_dir_all(path);
    });
}
