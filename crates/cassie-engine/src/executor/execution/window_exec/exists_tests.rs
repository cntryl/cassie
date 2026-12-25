//! Reached aggregate arguments retain controls on the EXISTS window path.
use super::*;
use crate::app::Cassie;
use crate::config::{CassieRuntimeConfig, CassieRuntimeLimits};
use crate::executor::execution::source::SourceExecutionEnv;
use crate::sql::ast::{QueryStatement, SelectStatement};
use crate::types::Value;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use std::collections::HashMap;
use std::time::Instant;

/// The argument deletes a key first, so evaluating it copies the document and scans its text.
fn select(filter: &str) -> SelectStatement {
    let sql = format!(
        "SELECT var_pop(((doc - 'x') ->> 'n')::numeric) FILTER (WHERE {filter}) OVER () \
         FROM records"
    );
    let parsed = crate::sql::parse_statement(&sql).expect("window SQL");
    let QueryStatement::Select(select) = parsed.statement else {
        panic!("SELECT");
    };
    *select
}

fn run(
    cassie: &Cassie,
    select: &SelectStatement,
    controls: &QueryExecutionControls,
) -> Result<Vec<Batch>, QueryError> {
    let functions = HashMap::new();
    let env = SourceExecutionEnv {
        cassie,
        session: None,
        binding_context: None,
        user_functions: &functions,
        params: &[],
        parameter_type_oids: &[],
        controls,
        columns: None,
    };
    let row = super::super::BatchRow::new(vec![(
        "doc".into(),
        Value::Json(serde_json::json!({"n": "3.125"})),
    )]);
    apply_resolving(
        &env,
        &CteContext::new(),
        &select.source,
        vec![vec![row]],
        &select.projection,
        None,
    )
}

#[test]
fn should_cancel_during_reached_json_argument_scan_on_exists_window_path() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("fixture");
    let select = select("EXISTS (SELECT 1)");
    let cancel = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancel.clone(),
    );
    crate::executor::filter::cancel_raw_scan_once(Some(cancel.clone()));

    // Act
    let result = run(&cassie, &select, &controls);

    // Assert
    crate::executor::filter::cancel_raw_scan_once(None);
    assert!(cancel.is_canceled(), "actual JSON scan must reach the hook");
    assert!(result.is_err());
    drop(result);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_cancel_during_json_leaf_copy_on_exists_window_path() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("fixture");
    let select = select("EXISTS (SELECT 1)");
    let cancel = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancel.clone(),
    );
    crate::executor::filter::cancel_json_leaf_copy_once(cancel.clone(), 1);

    // Act
    let result = run(&cassie, &select, &controls);

    // Assert
    assert!(cancel.is_canceled(), "actual leaf copy must reach the hook");
    assert!(result.is_err());
    drop(result);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_cancel_during_json_path_function_scan_on_exists_window_path() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("fixture");
    let parsed = crate::sql::parse_statement(
        "SELECT var_pop(jsonb_extract_path_text(doc, 'n')::numeric) \
         FILTER (WHERE EXISTS (SELECT 1)) OVER () FROM records",
    )
    .expect("window SQL");
    let QueryStatement::Select(select) = parsed.statement else {
        panic!("SELECT");
    };
    let cancel = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancel.clone(),
    );
    crate::executor::filter::cancel_function_path_scan_once(cancel.clone());

    // Act
    let result = run(&cassie, &select, &controls);

    // Assert
    assert!(
        cancel.is_canceled(),
        "actual function scan must reach the hook"
    );
    assert!(result.is_err());
    drop(result);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_not_copy_json_leaf_when_exists_window_filter_is_false() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("fixture");
    let select = select("FALSE AND EXISTS (SELECT 1)");
    let cancel = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancel.clone(),
    );
    crate::executor::filter::cancel_json_leaf_copy_once(cancel.clone(), 1);

    // Act
    let result = run(&cassie, &select, &controls);
    crate::executor::filter::clear_json_leaf_copy_cancellation();

    // Assert
    assert!(!cancel.is_canceled());
    let output = result.expect("false filter skips argument");
    drop(output);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_skip_the_argument_when_exists_window_filter_is_false_or_null() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("fixture");
    for predicate in ["FALSE AND EXISTS (SELECT 1)", "NULL AND EXISTS (SELECT 1)"] {
        let select = select(predicate);
        let cancel = QueryCancellationHandle::new();
        let controls = QueryExecutionControls::with_cancellation(
            &CassieRuntimeLimits::default(),
            Instant::now(),
            cancel.clone(),
        );
        crate::executor::filter::cancel_raw_scan_once(Some(cancel.clone()));

        // Act
        let output = run(&cassie, &select, &controls).expect("filtered frame");

        // Assert
        crate::executor::filter::cancel_raw_scan_once(None);
        assert!(!cancel.is_canceled(), "excluded argument was reached");
        assert!(matches!(
            output[0][0].entries().last().expect("result").1,
            Value::Null
        ));
        drop(output);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_retain_result_with_enforce_measured_exists_window_overlap() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("fixture");
    let select = select("EXISTS (SELECT 1)");
    let baseline =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());
    let output = run(&cassie, &select, &baseline).expect("baseline");
    let peak = baseline.peak_query_memory_bytes();
    let retained = baseline.current_query_memory_bytes();

    // Act
    drop(output);
    let released = baseline.current_query_memory_bytes();
    let results = [(peak, true), (peak - 1, false)].map(|(budget, succeeds)| {
        let controls = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: budget,
                query_timeout_ms: 0,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        );
        let result = run(&cassie, &select, &controls);
        let matches = result.is_ok() == succeeds;
        drop(result);
        (matches, controls.current_query_memory_bytes())
    });

    // Assert
    assert!(retained > 0);
    assert_eq!(released, 0);
    assert_eq!(results, [(true, 0), (true, 0)]);
}

#[test]
fn should_release_window_owners_when_exists_resolution_fails() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("fixture");
    let select = select("EXISTS (SELECT 1 FROM missing_exists_source)");
    let controls =
        QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());

    // Act
    let result = run(&cassie, &select, &controls);

    // Assert
    assert!(result.is_err());
    drop(result);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}
