use super::{DocumentWriteBatchContext, DocumentWriteBatchOptions, DocumentWriteOp, Midge};
use cassie_core::catalog::storage_metadata::{CollectionMeta, CollectionStorageMode};
use cassie_core::types::{DataType, FieldSchema, Schema};

fn fixture(mode: CollectionStorageMode) -> (Midge, String, DocumentWriteBatchContext) {
    let midge = Midge::new_in_memory("postgres").expect("memory Midge");
    midge.ensure_families_ready().expect("storage families");
    let collection = midge.canonical_collection_name("prepared_put");
    let schema = Schema {
        fields: vec![FieldSchema {
            name: "body".to_owned(),
            data_type: DataType::Text,
            nullable: false,
        }],
    };
    let metadata = CollectionMeta::new_with_storage_mode(&collection, None, mode);
    midge
        .create_collection_with_meta(&collection, &schema, &metadata)
        .expect("collection in the requested mode");
    let options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
    let context = midge
        .document_write_batch_context(&collection, &options)
        .expect("document preparation context");
    (midge, collection, context)
}

fn prepare_blob(
    midge: &Midge,
    collection: &str,
    context: &DocumentWriteBatchContext,
    body: &str,
) -> Option<Vec<u8>> {
    let operations = [DocumentWriteOp::Put {
        id: "one".to_owned(),
        payload: serde_json::json!({"body": body}),
    }];
    let mut prepared =
        Midge::prepare_document_writes(collection, &[&operations], context, &midge.value_hooks())
            .expect("prepare put");
    assert_eq!(prepared.rows.len(), 1);
    prepared.rows.pop().expect("one prepared put").row_blob
}

#[test]
fn should_not_build_a_row_blob_for_a_column_authoritative_put() {
    // Arrange
    let (midge, collection, context) = fixture(CollectionStorageMode::ColumnStore);

    // Act
    let prepared = prepare_blob(&midge, &collection, &context, "column");

    // Assert
    assert!(prepared.is_none());
}

#[test]
fn should_build_a_row_blob_for_a_row_authoritative_put() {
    // Arrange
    let (midge, collection, context) = fixture(CollectionStorageMode::RowStore);

    // Act
    let prepared = prepare_blob(&midge, &collection, &context, "row");

    // Assert
    assert!(prepared.is_some_and(|blob| !blob.is_empty()));
}

/// Refs #1630. Inspect the primary write before eager maintenance can replace its hashes.
#[test]
fn should_encode_each_row_once_and_hash_the_stored_canonical_payload() {
    // Arrange
    let midge = Midge::new_in_memory("postgres").expect("memory Midge");
    let collection = midge.canonical_collection_name("primary_hash");
    let schema = Schema {
        fields: vec![
            FieldSchema {
                name: "bytes".to_owned(),
                data_type: DataType::Bytea,
                nullable: false,
            },
            FieldSchema {
                name: "note".to_owned(),
                data_type: DataType::Text,
                nullable: true,
            },
        ],
    };
    midge.create_collection(&collection, schema).unwrap();
    let mut options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
    options.refresh_after_commit = false;
    let writes = [
        ("missing", serde_json::json!({"bytes": r"\xAA"})),
        ("null", serde_json::json!({"bytes": r"\xAA", "note": null})),
    ]
    .map(|(id, payload)| DocumentWriteOp::Put {
        id: id.to_owned(),
        payload,
    });
    let expected_encodings = writes.len();
    let before = crate::row_blob::ROW_ENCODINGS.get();

    // Act
    let report = midge
        .apply_document_write_batch_with_options(&collection, Vec::from(writes), &options)
        .unwrap();
    let encodings = crate::row_blob::ROW_ENCODINGS.get() - before;

    // Assert
    assert_eq!(encodings, expected_encodings);
    assert_eq!(report.row_delta, 2);
    assert!(midge
        .has_projection_hash_maintenance_debt(&collection)
        .unwrap());
    let tx = midge.begin_data_readonly_tx_for(&collection).unwrap();
    for id in ["missing", "null"] {
        let payload = midge
            .get_document(&collection, id)
            .unwrap()
            .unwrap()
            .payload;
        assert_eq!(payload["bytes"], r"\xaa");
        assert_eq!(payload.get("note").is_some(), id == "null");
        let expected = midge
            .compute_expected_row_hash(&collection, id, &payload)
            .unwrap();
        let (key, bytes) = expected.stored_entry().unwrap();
        let stored = tx.get(&key).unwrap().unwrap();
        // The computation timestamp occupies bytes 10 through 17.
        assert_eq!(stored.len(), bytes.len());
        assert_eq!(stored[..10], bytes[..10]);
        assert_eq!(stored[18..], bytes[18..]);
    }
}

/// Refs #2070. A plain write has no normalized vectors to stamp under the epoch lock.
#[test]
fn should_skip_the_second_schema_read_for_empty_vector_work() {
    // Arrange
    let (midge, collection, context) = fixture(CollectionStorageMode::RowStore);
    let mut options = DocumentWriteBatchOptions::buffered(midge.write_options_buffered());
    options.refresh_after_commit = false;
    let writes = [DocumentWriteOp::Put {
        id: "one".to_owned(),
        payload: serde_json::json!({"body": "plain"}),
    }];
    let prepared =
        Midge::prepare_document_writes(&collection, &[&writes], &context, &midge.value_hooks())
            .unwrap();
    let (family, publication) = midge
        .data_epoch_publication_for_collection(&collection)
        .unwrap();
    let epoch = midge.data_epoch().unwrap();
    let guard = publication.lock_data_epoch_write().unwrap();
    let mut tx = midge.begin_data_rw_tx(family).unwrap();
    let applied = midge
        .apply_prepared_document_write_batches(
            &mut tx,
            vec![(&collection, context, prepared)],
            &options,
        )
        .unwrap();
    let before = publication.epochs.metadata.metrics();

    // Act
    let reports = midge
        .finish_document_write_batches(&options, tx, applied, guard)
        .unwrap();
    let after = publication.epochs.metadata.metrics();

    // Assert
    assert_eq!(after, before);
    assert_eq!(reports[&collection].data_epoch, Some(epoch + 1));
    assert_eq!(midge.data_epoch().unwrap(), epoch + 1);
    assert_eq!(
        midge
            .get_document(&collection, "one")
            .unwrap()
            .unwrap()
            .payload,
        serde_json::json!({"body": "plain"})
    );
}

/// Refs #1630. The two fresh loaders also own the exact row blob that they write.
#[test]
fn should_reuse_the_fresh_row_encoding_for_both_loader_hashes() {
    for time_series in [false, true] {
        // Arrange
        let (midge, collection, _) = fixture(CollectionStorageMode::RowStore);
        let payload = serde_json::json!({"body": "fresh"});
        let rows = vec![(Some("one".to_owned()), payload.clone())];
        let expected = midge
            .compute_expected_row_hash(&collection, "one", &payload)
            .unwrap();
        let before = crate::row_blob::ROW_ENCODINGS.get();

        // Act
        let ids = if time_series {
            midge.put_fresh_time_series_documents(&collection, rows)
        } else {
            midge.put_fresh_documents(&collection, rows)
        }
        .unwrap();
        let encodings = crate::row_blob::ROW_ENCODINGS.get() - before;

        // Assert
        assert_eq!(ids, ["one"]);
        assert_eq!(encodings, 1);
        let stored = midge.row_hash(&collection, "one").unwrap().unwrap();
        assert_eq!(stored.digest, expected.digest);
    }
}

/// Refs #1630. A failed row put takes precedence over a failed canonical hash decode.
#[test]
fn should_preserve_row_failure_precedence_and_roll_back_a_rejected_json_hash() {
    use crate::adapter::{
        document_write_failure_point_test_guard, set_document_write_failure_point, CassieError,
        DocumentWriteFailurePoint, StorageValueHooks,
    };

    // Arrange
    let _guard = document_write_failure_point_test_guard();
    let midge = Midge::new_in_memory("postgres").expect("memory Midge");
    midge
        .install_value_hooks(StorageValueHooks {
            decode_json: |_| Err(CassieError::Parse("hash decode rejected".to_owned())),
            ..StorageValueHooks::default()
        })
        .unwrap();
    let collection = midge.canonical_collection_name("rejected_json_hash");
    midge
        .create_collection(
            &collection,
            Schema {
                fields: vec![FieldSchema {
                    name: "body".to_owned(),
                    data_type: DataType::Jsonb,
                    nullable: false,
                }],
            },
        )
        .unwrap();
    let write = || {
        midge.put_document(
            &collection,
            Some("one".to_owned()),
            serde_json::json!({"body": {"k": 1}}),
        )
    };
    let epoch = midge.data_epoch().unwrap();
    let generation = midge.collection_generation(&collection).unwrap();
    set_document_write_failure_point(Some(DocumentWriteFailurePoint::Row));

    // Act
    let row_error = write().unwrap_err();
    let decode_error = write().unwrap_err();

    // Assert
    assert!(
        matches!(row_error, CassieError::Execution(message) if message.contains("injected test failure"))
    );
    assert!(
        matches!(decode_error, CassieError::Parse(message) if message.contains("hash decode rejected"))
    );
    assert_eq!(midge.data_epoch().unwrap(), epoch);
    assert_eq!(
        midge.collection_generation(&collection).unwrap(),
        generation
    );
    assert!(midge.get_document(&collection, "one").unwrap().is_none());
    assert!(midge.row_hash(&collection, "one").unwrap().is_none());
    assert!(!midge
        .has_projection_hash_maintenance_debt(&collection)
        .unwrap());
}
