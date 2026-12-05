use super::{prepare_index_payload, CassieError, NativePublicationControlScope, RowSchema};
use crate::adapter::request_test_support::TestRequest;
use cassie_core::types::{DataType, Schema};

#[test]
fn should_admit_canonical_index_payload_copy_before_retaining_it() {
    // Arrange
    let schema: Schema = [
        ("key".into(), DataType::Bytea),
        ("note".into(), DataType::Text),
    ]
    .into_iter()
    .collect();
    let schema = RowSchema::from_schema(&schema);
    let payload = serde_json::json!({"key": "\\xAA", "note": "x".repeat(1024)});
    let tight = TestRequest::with_budget(1024);
    let fitting = TestRequest::with_budget(8192);

    // Act
    let rejected = {
        let _scope = NativePublicationControlScope::enter(Some(&tight.context()));
        prepare_index_payload(&schema, &payload)
    };
    let (canonical, memory) = {
        let _scope = NativePublicationControlScope::enter(Some(&fitting.context()));
        prepare_index_payload(&schema, &payload).expect("fit canonical payload copy")
    };
    let retained = fitting.current_query_memory_bytes();

    // Assert
    assert!(matches!(rejected, Err(CassieError::ResourceLimit(_))));
    assert_eq!(tight.current_query_memory_bytes(), 0);
    assert_eq!(canonical["key"], "\\xaa");
    assert!(retained >= 1024);
    drop(canonical);
    drop(memory);
    assert_eq!(fitting.current_query_memory_bytes(), 0);
}
