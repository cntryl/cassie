//! Admission limits and failure atomicity for the JSON element sources, over the embedded API.

use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::types::Value;
use cassie_runtime::CassieError;

const MEMORY_BUDGET_BYTES: usize = 4 * 1024 * 1024;
const RESULT_ROW_LIMIT: usize = 3;

fn configured_cassie(memory_budget: usize, max_result_rows: usize) -> Cassie {
    let mut config = crate::support_sql::with_test_root_password(
        CassieRuntimeConfig::from_env().expect("runtime config"),
    );
    config.limits.query_memory_budget_bytes = memory_budget;
    config.limits.max_result_rows = max_result_rows;
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("configured cassie");
    cassie.startup().expect("startup");
    cassie
}

fn array_of(count: usize) -> String {
    format!("[{}]", vec!["0"; count].join(","))
}

#[test]
fn should_admit_a_small_expansion_given_a_four_mib_memory_budget() {
    // Gate proven: combined admission (decode bound or expansion bytes) accepts a small input.
    // Arrange
    let cassie = configured_cassie(MEMORY_BUDGET_BYTES, usize::MAX);
    let session = cassie.create_session("tester", None);
    let small = format!("SELECT value FROM jsonb_array_elements('{}')", array_of(16));
    // Act
    let admitted = cassie.execute_sql(&session, &small, vec![]);
    // Assert
    assert_eq!(admitted.expect("small expansion").rows().len(), 16);
    assert_eq!(
        cassie.metrics()["query"]["current_accounted_memory_bytes"],
        0
    );
}

#[test]
fn should_reject_an_oversized_expansion_given_a_four_mib_memory_budget() {
    // Gate proven: combined admission (decode bound or expansion bytes, whichever trips first).
    // The decode bound is 192 bytes per input byte, so it normally trips before the row total;
    // no byte oracle exists to isolate the expansion gate deterministically.
    // Arrange
    let cassie = configured_cassie(MEMORY_BUDGET_BYTES, usize::MAX);
    let session = cassie.create_session("tester", None);
    let oversized = format!(
        "SELECT value FROM jsonb_array_elements('{}')",
        array_of(100_000)
    );
    let before = cassie.metrics();
    // Act
    let rejected = cassie.execute_sql(&session, &oversized, vec![]);
    // Assert
    assert!(matches!(rejected, Err(CassieError::ResourceLimit(_))));
    let after = cassie.metrics();
    assert_eq!(after["query"]["current_accounted_memory_bytes"], 0);
    assert_eq!(
        after["query"]["rows_returned_total"], before["query"]["rows_returned_total"],
        "the rejected expansion must not publish rows"
    );
}

#[test]
fn should_admit_exactly_the_result_row_limit_given_array_elements() {
    // Arrange
    let cassie = configured_cassie(MEMORY_BUDGET_BYTES, RESULT_ROW_LIMIT);
    let session = cassie.create_session("tester", None);
    let at_limit = "SELECT value FROM jsonb_array_elements('[1,2,3]'::jsonb)";
    // Act
    let admitted = cassie.execute_sql(&session, at_limit, vec![]);
    // Assert
    let texts = admitted
        .expect("expansion at the row limit")
        .rows()
        .iter()
        .map(|row| match &row[0] {
            Value::Json(value) => value.to_string(),
            Value::String(text) => text.clone(),
            _ => String::new(),
        })
        .collect::<Vec<_>>();
    assert_eq!(texts, vec!["1", "2", "3"]);
}

#[test]
fn should_reject_one_row_above_the_result_row_limit_given_array_elements() {
    // Arrange
    let cassie = configured_cassie(MEMORY_BUDGET_BYTES, RESULT_ROW_LIMIT);
    let session = cassie.create_session("tester", None);
    let above_limit = "SELECT value FROM jsonb_array_elements('[1,2,3,4]'::jsonb)";
    // Act
    let rejected = cassie.execute_sql(&session, above_limit, vec![]);
    // Assert
    assert!(matches!(rejected, Err(CassieError::ResourceLimit(_))));
    assert_eq!(
        cassie.metrics()["query"]["current_accounted_memory_bytes"],
        0
    );
}

#[test]
fn should_release_expansion_memory_given_a_wrong_shape_error_after_admission() {
    // Arrange
    let cassie = configured_cassie(MEMORY_BUDGET_BYTES, usize::MAX);
    let session = cassie.create_session("tester", None);
    let before = cassie.metrics();
    // Act
    let rejected = cassie.execute_sql(
        &session,
        "SELECT value FROM jsonb_array_elements('{\"a\":1}'::jsonb)",
        vec![],
    );
    // Assert
    assert!(matches!(
        rejected,
        Err(CassieError::InvalidParameterValue(_))
    ));
    let after = cassie.metrics();
    assert_eq!(after["query"]["current_accounted_memory_bytes"], 0);
    assert_eq!(
        after["query"]["rows_returned_total"],
        before["query"]["rows_returned_total"]
    );
}

#[test]
fn should_expand_a_large_single_string_given_a_budget_of_a_few_times_its_length() {
    // Arrange
    let cassie = configured_cassie(512 * 1024, usize::MAX);
    let session = cassie.create_session("tester", None);
    let text = "x".repeat(30_000);
    // Act
    let results = ["jsonb_array_elements", "json_array_elements"].map(|function| {
        let sql = format!("SELECT value FROM {function}('[\"{text}\"]')");
        cassie.execute_sql(&session, &sql, vec![])
    });
    // Assert
    for result in results {
        assert_eq!(result.expect("the document fits").rows().len(), 1);
    }
    assert_eq!(
        cassie.metrics()["query"]["current_accounted_memory_bytes"],
        0
    );
}

#[test]
fn should_reject_a_large_single_string_before_decode_given_a_small_retained_row() {
    // Gate proven: decode admission. The retained row is about 30 KB, but the text, its parsed
    // form and the row together exceed 128 KiB, so the reservation made before parsing must fail.
    // Arrange
    let cassie = configured_cassie(128 * 1024, usize::MAX);
    let session = cassie.create_session("tester", None);
    let binary_sql = format!(
        "SELECT value FROM jsonb_array_elements('[\"{}\"]')",
        "x".repeat(30_000)
    );
    let text_sql = format!(
        "SELECT value FROM json_array_elements('[\"{}\"]')",
        "x".repeat(30_000)
    );
    let before = cassie.metrics();
    // Act
    let binary_result = cassie.execute_sql(&session, &binary_sql, vec![]);
    let text_result = cassie.execute_sql(&session, &text_sql, vec![]);
    // Assert
    assert!(matches!(binary_result, Err(CassieError::ResourceLimit(_))));
    assert!(matches!(text_result, Err(CassieError::ResourceLimit(_))));
    let after = cassie.metrics();
    assert_eq!(after["query"]["current_accounted_memory_bytes"], 0);
    assert_eq!(
        after["query"]["rows_returned_total"],
        before["query"]["rows_returned_total"]
    );
}
