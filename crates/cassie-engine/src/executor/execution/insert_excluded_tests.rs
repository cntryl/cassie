use super::excluded_local_args;
use crate::config::CassieRuntimeLimits;
use crate::types::{extended::ExtendedType, DataType, Value};
use cassie_catalog::{CollectionSchema, FieldMeta};
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use std::time::Instant;

fn schema() -> CollectionSchema {
    CollectionSchema {
        collection: "excluded_scope".into(),
        fields: vec![FieldMeta {
            name: "nullable".into(),
            data_type: DataType::Jsonb,
            domain: None,
            is_indexed: false,
            boost: None,
        }],
    }
}

#[test]
fn should_admit_excluded_scope_given_bounded_memory_when_null_fields_are_materialized() {
    // Arrange
    let controls = |budget| {
        QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: budget,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        )
    };
    let scarce = controls(64);
    let ample = controls(8192);
    let payload = serde_json::json!({});

    // Act
    let denied = excluded_local_args(&payload, &schema(), &scarce);
    let admitted = excluded_local_args(&payload, &schema(), &ample).expect("admitted scope");

    // Assert
    assert!(denied
        .err()
        .expect("scope exceeds budget")
        .to_string()
        .contains("memory budget"));
    assert_eq!(scarce.current_query_memory_bytes(), 0);
    assert_eq!(admitted.values.get("excluded.nullable"), Some(&Value::Null));
    assert!(ample.current_query_memory_bytes() > 0);
    drop(admitted);
    assert_eq!(ample.current_query_memory_bytes(), 0);
}

#[test]
fn should_reject_excluded_scope_given_cancellation_before_materializing_fields() {
    // Arrange
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );
    cancellation.cancel();

    // Act
    let result = excluded_local_args(&serde_json::json!({}), &schema(), &controls);

    // Assert
    assert!(result
        .err()
        .expect("canceled scope")
        .to_string()
        .contains("query canceled"));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_reserve_numeric_key_workspace_beyond_a_copy_of_the_row() {
    // Arrange
    let mut schema = schema();
    schema.fields[0].data_type = DataType::Extended(ExtendedType::Numeric(None));
    let payload = serde_json::json!({"nullable": "-123456789012345678901234567890123456789.625"});
    let copy_bytes = cassie_runtime::accounted::json::retained_bytes(&payload).expect("copy size");
    let controls = |budget| {
        QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: budget,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        )
    };
    let tight = controls(copy_bytes);
    let ample = controls(8192);

    // Act
    let denied = super::reserve_key_workspace(&payload, &schema, &tight);
    let admitted = super::reserve_key_workspace(&payload, &schema, &ample)
        .expect("fit the row and numeric scratch");
    let admitted_bytes = admitted.bytes();
    drop(admitted);

    // Assert
    assert!(matches!(
        denied,
        Err(crate::executor::QueryError::Cassie(
            cassie_runtime::CassieError::ResourceLimit(_)
        ))
    ));
    assert_eq!(tight.current_query_memory_bytes(), 0);
    assert!(admitted_bytes > copy_bytes);
    assert_eq!(ample.current_query_memory_bytes(), 0);
}
