use super::*;
use crate::app::query_explain::{plan_line, structured_plan};
use crate::config::CassieRuntimeConfig;
use crate::types::Value;
use cassie_runtime::controls::QueryCancellationHandle;

fn fixture() -> (Cassie, CassieSession) {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("start fixture");
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE explain_memory_rows (value TEXT)",
            vec![],
        )
        .expect("create memory fixture");
    (cassie, session)
}

/// Refs #1869 and #1751.
#[test]
fn should_report_the_request_peak_at_execution_completion_in_both_formats() {
    // Arrange
    let (cassie, session) = fixture();
    let payload_bytes = 64 * 1024;
    cassie
        .execute_sql(
            &session,
            "INSERT INTO explain_memory_rows VALUES ($1)",
            vec![Value::String("x".repeat(payload_bytes))],
        )
        .expect("seed one accounted payload");
    let controls = cassie.runtime.query_controls(Instant::now());
    let sql = "SELECT value FROM explain_memory_rows";
    let parsed = cassie
        .parse_statement_for_session(Some(&session), sql)
        .expect("parse target");
    let physical = cassie
        .compile_physical_plan(parsed, Some(&session), Some(&controls))
        .expect("compile target");
    let mut text = plan_line(&cassie, &physical, &[], (Some(&session), &[]), &controls)
        .expect("render base text");
    let structured =
        structured_plan(&cassie, &physical, &[], &controls).expect("render base structure");
    let base_plan_peak = controls.peak_query_memory_bytes();
    let process_peak = 8 * 1024 * 1024;
    cassie.runtime.record_query_peak_memory(process_peak);

    // Act
    let report = cassie
        .run_explain_analyze(
            &session,
            &physical,
            vec![],
            &[],
            (&controls, None),
            &cassie.runtime.snapshot(),
        )
        .expect("execute analyzed target");
    let execution_peak = controls.peak_query_memory_bytes();
    let render_lease = controls
        .reserve_query_memory(execution_peak + 1)
        .expect("allocate after execution completed");
    append_explain_analyze(&mut text, &physical, &report, &controls).expect("render analyzed text");
    let structured = structured
        .try_with_analyze_with(&controls, |allocation| {
            structured_analyze(&physical, &report, allocation)
        })
        .expect("render analyzed structure");
    let plan = serde_json::to_value(structured).expect("serialize plan");

    // Assert
    assert_eq!(report.result.row_count(), 1);
    assert!(
        matches!(&report.result.rows()[0][0], Value::String(value) if value.len() == payload_bytes)
    );
    assert!(
        base_plan_peak < execution_peak,
        "execution should raise the request peak: {base_plan_peak} -> {execution_peak}"
    );
    assert!((payload_bytes..process_peak).contains(&execution_peak));
    assert!(controls.peak_query_memory_bytes() > execution_peak);
    assert_eq!(
        plan["analyze"]["statement_peak_accounted_memory_bytes"],
        execution_peak
    );
    let Value::String(text) = text.value() else {
        panic!("expected text plan");
    };
    let marker = format!("statement_peak_accounted_memory_bytes={execution_peak}");
    assert!(
        text.split_whitespace().any(|field| field == marker),
        "{text}"
    );
    drop(render_lease);
}

/// Refs #1869 and #1751.
#[test]
fn should_omit_statement_peak_memory_from_plain_explain() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    let output = cassie
        .explain_sql_with_cancellation_converted(
            &session,
            "EXPLAIN SELECT value FROM explain_memory_rows",
            vec![],
            &QueryCancellationHandle::new(),
            |output, _| Ok(output),
        )
        .expect("describe plan without execution");
    let plan = serde_json::to_value(output.plan()).expect("serialize plan");

    // Assert
    assert!(plan["analyze"].is_null(), "{plan}");
    let Value::String(text) = &output.result().rows()[0][0] else {
        panic!("expected text plan");
    };
    assert!(
        !text.contains("statement_peak_accounted_memory_bytes="),
        "{text}"
    );
}
