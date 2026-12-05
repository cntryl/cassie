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
