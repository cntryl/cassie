use std::time::Instant;

use super::{AdmittedJoin, BatchRow, QueryError, SourceRows};
use crate::config::CassieRuntimeLimits;
use crate::sql::ast::MutationSourceField;
use crate::types::{DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

const PAYLOAD_BYTES: usize = 512;

fn controls_with_budget(bytes: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: bytes,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    )
}

fn admit_one_pair(controls: &QueryExecutionControls) -> Result<AdmittedJoin, QueryError> {
    let source = SourceRows {
        fields: vec![MutationSourceField {
            qualifier: "source".into(),
            column: "payload".into(),
            data_type: DataType::Text,
            hidden: false,
        }],
        rows: vec![vec![Value::String("x".repeat(PAYLOAD_BYTES))]],
    };
    let target = BatchRow::new(vec![(
        "_id".into(),
        Value::String("original_target".into()),
    )]);
    AdmittedJoin::new(source, &[target], vec![vec![0]], controls)
}

#[test]
fn should_hold_joined_admission_memory_until_drop() {
    // Arrange
    let probe = controls_with_budget(4 * 1024);
    let measured_owner = admit_one_pair(&probe).expect("measure retained join");
    let bytes = probe.current_query_memory_bytes();
    drop(measured_owner);
    let exact = controls_with_budget(bytes);
    let below = controls_with_budget(bytes.saturating_sub(1));

    // Act
    let owner = admit_one_pair(&exact).expect("admit at the exact budget");
    let rejected = admit_one_pair(&below);

    // Assert
    assert!(
        bytes > PAYLOAD_BYTES,
        "admission must charge payload, target ID and pair storage"
    );
    assert_eq!(probe.current_query_memory_bytes(), 0);
    assert_eq!(exact.current_query_memory_bytes(), bytes);
    assert!(matches!(
        rejected,
        Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
    ));
    assert_eq!(below.current_query_memory_bytes(), 0);
    drop(owner);
    assert_eq!(exact.current_query_memory_bytes(), 0);
}
