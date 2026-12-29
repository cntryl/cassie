use cassie::app::Cassie;
use cassie::catalog::ProjectionVerificationState;
use cassie::types::Value;
use cassie_storage::adapter::{
    set_projection_hash_maintenance_failure_point, DocumentWriteBatchOptions, DocumentWriteOp,
};

use super::support_sql as support;
use support::{canonical_test_collection, data_dir, use_local_storage};

/// Refs #1630.
#[test]
fn should_expose_rebuilt_hash_coverage_after_renaming_a_pending_table() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        // Arrange
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(&session, "CREATE TABLE pending_source (value INT)", vec![])
            .unwrap();
        let source = canonical_test_collection(&cassie, "pending_source");
        let mut options =
            DocumentWriteBatchOptions::buffered(cassie.midge.write_options_buffered());
        options.refresh_after_commit = false;
        cassie
            .midge
            .apply_document_write_batch_with_options(
                &source,
                vec![DocumentWriteOp::Put {
                    id: "row".to_owned(),
                    payload: serde_json::json!({"value": 7}),
                }],
                &options,
            )
            .unwrap();
        let mut metadata = cassie.catalog.get_projection_metadata(&source).unwrap();
        metadata.hashes.root.state = ProjectionVerificationState::Incomplete;
        cassie.catalog.register_projection_metadata(metadata);

        // Act
        cassie
            .execute_sql(
                &session,
                "ALTER TABLE pending_source RENAME TO pending_target",
                vec![],
            )
            .unwrap();
        let target = canonical_test_collection(&cassie, "pending_target");
        let sql = format!(
            "SELECT root_state, root_digest, row_count \
             FROM pg_catalog.pg_projection_hashes WHERE projection_name = '{target}'"
        );
        let coverage = cassie.execute_sql(&session, &sql, vec![]).unwrap();

        // Assert
        let root = cassie.midge.root_hash(&target).unwrap().unwrap();
        let metadata = cassie.catalog.get_projection_metadata(&target).unwrap();
        assert_eq!(
            metadata.hashes.root.state,
            ProjectionVerificationState::Current
        );
        assert_eq!(
            coverage.rows(),
            vec![vec![
                Value::String("current".to_owned()),
                Value::String(root.digest),
                Value::Int64(1),
            ]]
        );
    });
}

#[test]
fn should_retry_projection_hash_debt_after_restart() {
    // Arrange
    use_local_storage();
    let path = data_dir("projection_hash_debt_recovery");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = Cassie::new_with_data_dir(&path).expect("create Cassie");
        cassie.startup().expect("start Cassie");
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(
                &session,
                "CREATE TABLE projection_hash_debt_docs (title TEXT)",
                vec![],
            )
            .expect("create table");
        let collection = canonical_test_collection(&cassie, "projection_hash_debt_docs");
        cassie
            .midge
            .put_fresh_documents(
                &collection,
                vec![(
                    Some("doc-1".to_string()),
                    serde_json::json!({"title": "before"}),
                )],
            )
            .expect("seed current projection hashes");
        assert!(cassie
            .midge
            .root_hash(&collection)
            .expect("read current root")
            .is_some());

        // Act
        set_projection_hash_maintenance_failure_point(true);
        cassie
            .midge
            .put_fresh_documents(
                &collection,
                vec![(
                    Some("doc-2".to_string()),
                    serde_json::json!({"title": "alpha"}),
                )],
            )
            .expect("durable write must not return a maintenance failure");
        assert!(cassie
            .midge
            .has_projection_hash_maintenance_debt(&collection)
            .expect("read durable debt"));
        assert!(cassie
            .midge
            .root_hash(&collection)
            .expect("read stale root")
            .is_none());
        drop(cassie);

        let restarted = Cassie::new_with_data_dir(&path).expect("reopen Cassie");
        restarted.startup().expect("recover projection hashes");

        // Assert
        assert!(!restarted
            .midge
            .has_projection_hash_maintenance_debt(&collection)
            .expect("debt should be cleared after recovery"));
        assert!(restarted
            .midge
            .root_hash(&collection)
            .expect("read recovered root")
            .is_some());
    });

    let _ = std::fs::remove_dir_all(path);
}
