//! Operator memory leases survive projection reconstruction of batch rows.
use crate::config::CassieRuntimeLimits;
use crate::sql::ast::SelectItem;
use crate::types::Value;
use cassie_executor::batch::BatchRow;
use cassie_runtime::controls::QueryExecutionControls;
use std::sync::Arc;
use std::time::Instant;

#[test]
fn should_preserve_operator_leases_across_projection_reconstruction() {
    // Arrange
    for borrowed in [false, true] {
        let controls =
            QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
        let source = Arc::new(controls.reserve_query_memory(512).expect("source lease"));
        let memory = Arc::new(controls.reserve_query_memory(1024).expect("operator lease"));
        let row = BatchRow::new(vec![("n".into(), Value::Int64(7))])
            .with_query_memory(Some(source))
            .retain_operator_memory(&controls, memory)
            .expect("handoff");
        let mut projection = vec![SelectItem::Column {
            name: "n".into(),
            alias: None,
        }];
        if borrowed {
            projection.push(SelectItem::Column {
                name: "n".into(),
                alias: Some("copy".into()),
            });
        }
        // Act
        let output = super::project_batches(
            vec![vec![row]],
            &projection,
            &[],
            None,
            &std::collections::HashMap::new(),
            None,
        )
        .expect("projection");
        // Assert
        assert!(
            controls.current_query_memory_bytes() >= 512 + 1024,
            "operator source released during projection: borrowed={borrowed}"
        );
        assert_eq!(output[0][0].get("n"), Some(&Value::Int64(7)));
        drop(output);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
