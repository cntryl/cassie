use super::*;
use crate::config::CassieRuntimeLimits;
use crate::executor::projection::project_batches;
use crate::types::Value;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::CassieError;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

const TEXT: usize = 4096;

fn controls(budget: usize) -> (QueryExecutionControls, QueryCancellationHandle) {
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: budget,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
        cancellation.clone(),
    );
    (controls, cancellation)
}

/// Rows charged for exactly what they hold, as every operator leaves them.
fn input(controls: &QueryExecutionControls, rows: usize) -> Vec<batch::Batch> {
    let mut batches = vec![(0..rows)
        .map(|_| {
            batch::BatchRow::new(vec![
                ("n".into(), Value::Int64(1)),
                ("body".into(), Value::String("s".repeat(TEXT))),
            ])
        })
        .collect()];
    batch::settle(controls, &mut batches, None).expect("input rows");
    batches
}

fn columns(name: &str, copies: usize) -> Vec<SelectItem> {
    (0..copies)
        .map(|index| SelectItem::Column {
            name: name.into(),
            alias: Some(format!("x{index}")),
        })
        .collect()
}

fn project(batches: Vec<batch::Batch>, projection: &[SelectItem]) -> Vec<batch::Batch> {
    project_batches(batches, projection, &[], None, &HashMap::new(), None).expect("projection")
}

#[test]
fn should_release_the_columns_a_projection_leaves_out() {
    // Arrange
    let (controls, _) = controls(1024 * 1024);
    let batches = input(&controls, 20);
    let projection = columns("n", 1);

    // Act
    let memory =
        ProjectionOutputMemory::admit(&controls, None, &batches, &projection).expect("admission");
    let mut projected = project(batches, &projection);
    memory.settle(&controls, &mut projected).expect("settle");

    // Assert
    assert!(controls.current_query_memory_bytes() < TEXT);
    assert!(controls.peak_query_memory_bytes() < 21 * (TEXT + 512));
    drop(projected);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_not_charge_values_twice_when_a_projection_moves_them() {
    // Arrange
    let (controls, _) = controls(22 * (TEXT + 512));
    let batches = input(&controls, 20);

    // Act
    let memory = ProjectionOutputMemory::admit(&controls, None, &batches, &[SelectItem::Wildcard])
        .expect("admission");
    let mut projected = project(batches, &[SelectItem::Wildcard]);
    memory.settle(&controls, &mut projected).expect("settle");

    // Assert
    assert_eq!(projected[0].len(), 20);
}

#[test]
fn should_refuse_copies_the_budget_cannot_hold_before_building_them() {
    // Arrange
    let (controls, _) = controls(2 * 20 * (TEXT + 512));
    let batches = input(&controls, 20);

    // Act
    let refused = ProjectionOutputMemory::admit(&controls, None, &batches, &columns("body", 3));

    // Assert
    assert!(matches!(
        refused.err(),
        Some(QueryError::Cassie(CassieError::ResourceLimit(_)))
    ));
}

#[test]
fn should_charge_an_expression_result_for_its_actual_size() {
    // Arrange
    let (controls, _) = controls(256 * 1024);
    let batches = input(&controls, 1);
    let projection = [SelectItem::Expr {
        expr: crate::sql::ast::Expr::IntegerLiteral(1),
        alias: Some("grown".into()),
    }];
    let memory =
        ProjectionOutputMemory::admit(&controls, None, &batches, &projection).expect("admission");
    drop(batches);
    let mut projected = vec![vec![batch::BatchRow::new(vec![(
        "grown".into(),
        Value::String("s".repeat(300 * 1024)),
    )])]];

    // Act
    let result = memory.settle(&controls, &mut projected);

    // Assert
    assert!(matches!(
        result,
        Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
    ));
    assert_eq!(projected.capacity(), 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_drop_projected_rows_before_a_cancellation_returns() {
    // Arrange
    let (controls, cancellation) = controls(1024 * 1024);
    let batches = input(&controls, 2);
    let outside = Arc::downgrade(&batches[0][0].query_memory().expect("input lease"));
    let projection = columns("body", 2);
    let memory =
        ProjectionOutputMemory::admit(&controls, None, &batches, &projection).expect("admission");
    let mut projected = project(batches, &projection);
    cancellation.cancel();

    // Act
    let result = memory.settle(&controls, &mut projected);

    // Assert
    assert!(matches!(&result, Err(QueryError::General(message)) if message == "query canceled"));
    assert_eq!(projected.capacity(), 0);
    assert!(outside.upgrade().is_none());
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_stop_projecting_when_the_results_outgrow_the_budget() {
    // Arrange
    let (controls, _) = controls(8 * 1024 * 1024);
    let batches = input(&controls, 1000);
    let projection = [SelectItem::Function {
        function: crate::sql::ast::FunctionCall {
            name: "repeat".into(),
            args: vec![
                crate::sql::ast::Expr::Column("body".into()),
                crate::sql::ast::Expr::IntegerLiteral(50),
            ],
            ..crate::sql::ast::FunctionCall::default()
        },
        alias: None,
    }];
    let mut memory =
        ProjectionOutputMemory::admit(&controls, None, &batches, &projection).expect("admission");
    let mut rows = 0;

    // Act
    let result = memory.project(&controls, batches, |batches, _| {
        rows += batches[0].len();
        project_batches(batches, &projection, &[], None, &HashMap::new(), None)
    });

    // Assert
    assert!(matches!(
        result,
        Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
    ));
    assert!(rows <= CHECKED_ROWS, "{rows} rows were projected");
    drop(memory);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_admit_the_document_that_a_projection_without_a_session_copies() {
    // Arrange
    let (controls, _) = controls(1024 * 1024);
    let session = CassieSession::new("tester".to_owned(), None)
        .with_statement_text("SELECT 1", &controls)
        .expect("session");
    let document = serde_json::json!({"a": 1, "wide": "x".repeat(8 * TEXT)});
    let row = batch::BatchRow::new(vec![("doc".into(), Value::Json(document))]);
    let mut batches = vec![vec![row]];
    batch::settle(&controls, &mut batches, None).expect("input row");
    let projection = [SelectItem::Expr {
        expr: crate::sql::parser::parse_expression("doc ->> 'a'").expect("expression"),
        alias: None,
    }];

    // Act
    let [with, without] = [Some(&session), None].map(|session| {
        let before = controls.current_query_memory_bytes();
        let memory = ProjectionOutputMemory::admit(&controls, session, &batches, &projection);
        let admitted = controls.current_query_memory_bytes() - before;
        drop(memory.expect("admission"));
        admitted
    });

    // Assert
    assert!(with < 2 * TEXT, "{with}");
    assert!(without > with + 8 * TEXT, "{without}");
}
