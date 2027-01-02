#![allow(unused_imports, dead_code)]
use crate::support_sql_fixture::sql_fixture_with_config;
use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, EmbeddingsRuntimeConfig, OpenAiRuntimeConfig};
use cassie::embeddings::{
    DEFAULT_EMBEDDING_MODEL, DistanceMetric, VectorIndexMetadata, VectorIndexRecord,
    VectorIndexType, openai::OpenAiConfig,
};
use cassie::types::{DataType, FieldSchema, Schema, Value, Vector};
use cassie_storage::adapter::StorageFamily;
use cntryl_midge::{TransactionMode, WriteOptions};

use super::support_sql as support;
use support::*;

#[test]
fn should_execute_delete_where_returning_rows() {
    // Arrange
    let path = data_dir("delete_where_returning");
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
                "CREATE TABLE delete_where_returning (title TEXT, status TEXT)",
                vec![],
            )
            .unwrap();
        cassie
            .execute_sql(
                &session,
                "INSERT INTO delete_where_returning (title, status) VALUES ('alpha', 'old')",
                vec![],
            )
            .unwrap();
        cassie
            .execute_sql(
                &session,
                "INSERT INTO delete_where_returning (title, status) VALUES ('beta', 'old')",
                vec![],
            )
            .unwrap();

        // Act
        let deleted = cassie
            .execute_sql(
                &session,
                "DELETE FROM delete_where_returning WHERE title = 'alpha' RETURNING _id, title",
                vec![],
            )
            .unwrap();
        let selected = cassie
            .execute_sql(
                &session,
                "SELECT title FROM delete_where_returning ORDER BY title ASC",
                vec![],
            )
            .unwrap();

        // Assert
        assert_eq!(deleted.command(), "DELETE 1");
        assert_eq!(deleted.rows().len(), 1);
        assert!(matches!(&deleted.rows()[0][0], Value::String(id) if !id.is_empty()));
        assert_eq!(deleted.rows()[0][1], Value::String("alpha".to_string()));
        assert_eq!(
            selected.rows(),
            vec![vec![Value::String("beta".to_string())]]
        );

        let _ = std::fs::remove_dir_all(path);
    });
}

/// Refs #2773
#[test]
fn should_join_comma_sources_for_delete_using_equalities() {
    // Arrange
    let mut config = CassieRuntimeConfig::from_env().expect("runtime config");
    config.limits.query_memory_budget_bytes = 32 * 1024 * 1024;
    let fixture = sql_fixture_with_config("delete-comma-source-join", &[], config);
    for sql in [
        "CREATE TABLE a (k INT PRIMARY KEY, x INT)",
        "CREATE TABLE b (k INT PRIMARY KEY)",
        "CREATE TABLE c3 (k INT PRIMARY KEY)",
        "INSERT INTO a SELECT k, k FROM generate_series(1, 20000) AS rows(k)",
        "INSERT INTO b SELECT k FROM generate_series(1, 5000) AS rows(k)",
        "INSERT INTO c3 VALUES (10)",
    ] {
        fixture.execute(sql).unwrap();
    }

    // Act
    let delete = fixture.execute(
        "DELETE FROM c3 USING a, b \
         WHERE a.x = b.k AND c3.k = a.k AND (a.k > 7 OR b.k < 9)",
    );
    let rows = fixture.rows("SELECT k FROM c3");

    // Assert
    assert_eq!(delete.expect("delete joined sources").command(), "DELETE 1");
    assert_eq!(rows, Vec::<Vec<Value>>::new());
}

#[test]
fn should_execute_delete_returning_scalar_function() {
    // Arrange
    let path = data_dir("delete_returning_function");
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
                "CREATE TABLE delete_returning_function (title TEXT)",
                vec![],
            )
            .unwrap();
        cassie
            .execute_sql(
                &session,
                "INSERT INTO delete_returning_function (title) VALUES ('ALPHA')",
                vec![],
            )
            .unwrap();

        // Act
        let deleted = cassie
            .execute_sql(
                &session,
                "DELETE FROM delete_returning_function RETURNING lower(title) AS normalized",
                vec![],
            )
            .unwrap();

        // Assert
        assert_eq!(deleted.columns()[0].name, "normalized");
        assert_eq!(
            deleted.rows(),
            vec![vec![Value::String("alpha".to_string())]]
        );

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_report_zero_rows_for_delete_without_matches() {
    // Arrange
    let path = data_dir("delete_no_match");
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
                "CREATE TABLE delete_no_match (title TEXT)",
                vec![],
            )
            .unwrap();
        cassie
            .execute_sql(
                &session,
                "INSERT INTO delete_no_match (title) VALUES ('alpha')",
                vec![],
            )
            .unwrap();

        // Act
        let deleted = cassie
            .execute_sql(
                &session,
                "DELETE FROM delete_no_match WHERE title = 'missing' RETURNING title",
                vec![],
            )
            .unwrap();
        let selected = cassie
            .execute_sql(&session, "SELECT title FROM delete_no_match", vec![])
            .unwrap();

        // Assert
        assert_eq!(deleted.command(), "DELETE 0");
        assert_eq!(
            deleted.rows(),
            [] as [std::vec::Vec<cassie::types::Value>; 0]
        );
        assert_eq!(selected.rows().len(), 1);

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_ignore_legacy_fallback_key_for_sql_delete() {
    // Arrange
    let path = data_dir("delete_legacy_cleanup");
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
                "CREATE TABLE delete_legacy_cleanup (title TEXT)",
                vec![],
            )
            .unwrap();
        let collection = canonical_test_collection(&cassie, "delete_legacy_cleanup");
        let inserted = cassie
            .execute_sql(
                &session,
                "INSERT INTO delete_legacy_cleanup (title) VALUES ('alpha') RETURNING _id",
                vec![],
            )
            .unwrap();
        let row_id = match &inserted.rows()[0][0] {
            Value::String(value) => value.clone(),
            _ => panic!("expected row id"),
        };
        put_legacy_document(
            &cassie,
            &collection,
            &row_id,
            &serde_json::json!({"title": "stale"}),
        );

        // Act
        cassie
            .execute_sql(
                &session,
                "DELETE FROM delete_legacy_cleanup WHERE title = 'alpha'",
                vec![],
            )
            .unwrap();
        let deleted = cassie.midge.get_document(&collection, &row_id).unwrap();

        // Assert
        assert!(deleted.is_none());

        let _ = std::fs::remove_dir_all(path);
    });
}
