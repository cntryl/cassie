use super::excluded_local_args;
use crate::config::CassieRuntimeLimits;
use crate::types::{DataType, Value};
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
fn should_reserve_numeric_conflict_probe_workspace_beyond_the_payload_clone() {
    // Arrange
    let cassie = crate::app::Cassie::new_in_memory_with_config(
        crate::config::CassieRuntimeConfig::default(),
    )
    .expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE probe_memory (id NUMERIC PRIMARY KEY)",
            vec![],
        )
        .expect("create probe table");
    let input = serde_json::json!("-123456789012345678901234567890123456789.625");
    let payload = serde_json::json!({"id": input.clone()});
    let clone_bytes =
        cassie_runtime::accounted::json::retained_bytes(&payload).expect("clone size");
    let controls = |budget| {
        QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: budget,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        )
    };
    let tight = controls(clone_bytes);
    let ample = controls(8192);

    // Act
    let denied = super::canonical_conflict_probe_payload(&cassie, "probe_memory", &payload, &tight);
    let admitted =
        super::canonical_conflict_probe_payload(&cassie, "probe_memory", &payload, &ample)
            .expect("fit payload and numeric scratch");
    let expected =
        crate::types::extended::index_key::numeric_index_carrier(&input).expect("numeric key");

    // Assert
    assert!(matches!(
        denied,
        Err(crate::executor::QueryError::Cassie(
            cassie_runtime::CassieError::ResourceLimit(_)
        ))
    ));
    assert_eq!(tight.current_query_memory_bytes(), 0);
    assert_eq!(admitted.get()["id"], expected);
    assert!(ample.peak_query_memory_bytes() > ample.current_query_memory_bytes());
    drop(admitted);
    assert_eq!(ample.current_query_memory_bytes(), 0);
}
