//! PostgreSQL 18.6 observed `ParameterStatus`, notice, and zero-column result
//! framing for Simple Query and extended cycles.

use crate::support_parameter_occurrence_wire::{run_script, Step};
use crate::support_pgwire as wire;

type Batch = Vec<(u8, Vec<u8>)>;

fn simple(sql: &str) -> Step {
    Step::ThroughReady(vec![wire::simple_query_frame(sql)])
}

fn simple_batch(label: &str, setup: &[&str], sql: &str) -> Batch {
    let mut steps: Vec<Step> = setup.iter().map(|setup| simple(setup)).collect();
    steps.push(simple(sql));
    run_script(label, steps).pop().expect("final batch")
}

fn statuses(batch: &Batch) -> Vec<(String, String)> {
    batch
        .iter()
        .filter(|(tag, _)| *tag == b'S')
        .map(|(_, payload)| {
            let separator = payload.iter().position(|byte| *byte == 0).expect("key");
            let value = &payload[separator + 1..payload.len() - 1];
            (
                String::from_utf8_lossy(&payload[..separator]).into_owned(),
                String::from_utf8_lossy(value).into_owned(),
            )
        })
        .collect()
}

fn tags(batch: &Batch) -> String {
    batch.iter().map(|(tag, _)| char::from(*tag)).collect()
}

fn notices(batch: &Batch) -> Vec<(String, String, String)> {
    batch
        .iter()
        .filter(|(tag, _)| *tag == b'N')
        .map(|(_, payload)| {
            let fields = wire::parse_error_fields(payload);
            let field = |kind: char| {
                fields
                    .iter()
                    .find(|(key, _)| *key == kind)
                    .map_or_default(|(_, value)| value.clone())
            };
            (field('V'), field('C'), field('M'))
        })
        .collect()
}

fn notice_triple(severity: &str, code: &str, message: &str) -> (String, String, String) {
    (severity.to_owned(), code.to_owned(), message.to_owned())
}

fn command_tags(batch: &Batch) -> Vec<String> {
    batch
        .iter()
        .filter(|(tag, _)| *tag == b'C')
        .map(|(_, payload)| String::from_utf8_lossy(&payload[..payload.len() - 1]).into_owned())
        .collect()
}

fn extended_cycle(statements: &[&str]) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    for (index, sql) in statements.iter().enumerate() {
        let statement = format!("report_statement_{index}");
        let portal = format!("report_portal_{index}");
        frames.push(wire::parse_frame(&statement, sql));
        frames.push(wire::bind_frame(&portal, &statement, &[]));
        frames.push(wire::execute_frame(&portal));
    }
    frames.push(wire::sync_frame());
    frames
}

#[test]
fn should_warn_when_set_local_runs_in_a_standalone_query() {
    // Arrange
    let sql = "SET LOCAL application_name='x'";

    // Act
    let batch = simple_batch("report-set-local-warning", &[], sql);

    // Assert
    assert_eq!(
        notices(&batch),
        vec![notice_triple(
            "WARNING",
            "25P01",
            "SET LOCAL can only be used in transaction blocks"
        )]
    );
}

#[test]
fn should_not_warn_when_set_local_runs_in_a_multi_statement_query() {
    // Arrange
    let sql = "SET LOCAL application_name='x'; SELECT 1";

    // Act
    let batch = simple_batch("report-set-local-multi", &[], sql);

    // Assert
    assert_eq!(notices(&batch), Vec::new());
}

#[test]
fn should_not_report_parameter_status_for_a_standalone_set_local() {
    // Arrange
    let sql = "SET LOCAL application_name='x'";

    // Act
    let batch = simple_batch("report-set-local-status", &[], sql);

    // Assert
    assert_eq!(statuses(&batch), Vec::new());
}

#[test]
fn should_not_report_parameter_status_when_a_query_fails_after_set() {
    // Arrange
    let sql = "SET application_name='s'; SELECT 1/0";

    // Act
    let batch = simple_batch("report-failed-set", &[], sql);

    // Assert
    assert_eq!(tags(&batch), "CEZ");
}

#[test]
fn should_report_changed_parameter_status_once_before_ready() {
    // Arrange
    let sql = "SET application_name='a'; SET application_name='b'";

    // Act
    let batch = simple_batch("report-changed-once", &[], sql);

    // Assert
    assert_eq!(tags(&batch), "CCSZ");
    assert_eq!(
        statuses(&batch),
        vec![("application_name".to_owned(), "b".to_owned())]
    );
}

#[test]
fn should_not_report_parameter_status_for_a_committed_set_local() {
    // Arrange
    let sql = "BEGIN; SET LOCAL application_name='lx'; COMMIT";

    // Act
    let batch = simple_batch("report-committed-set-local", &[], sql);

    // Assert
    assert_eq!(statuses(&batch), Vec::new());
}

#[test]
fn should_not_report_parameter_status_for_a_rolled_back_set() {
    // Arrange
    let sql = "BEGIN; SET application_name='q'; ROLLBACK";

    // Act
    let batch = simple_batch("report-rolled-back-set", &[], sql);

    // Assert
    assert_eq!(statuses(&batch), Vec::new());
}

#[test]
fn should_report_changed_parameter_status_once_for_an_extended_cycle() {
    // Arrange
    let cycle = extended_cycle(&["SET application_name='a'", "SET application_name='b'"]);

    // Act
    let batches = run_script("report-extended-once", vec![Step::ThroughReady(cycle)]);

    // Assert
    assert_eq!(
        statuses(&batches[0]),
        vec![("application_name".to_owned(), "b".to_owned())]
    );
}

#[test]
fn should_not_report_parameter_status_when_an_extended_cycle_fails_after_set() {
    // Arrange
    let cycle = extended_cycle(&["SET application_name='s'", "SELECT 1/0"]);

    // Act
    let batches = run_script("report-extended-failed", vec![Step::ThroughReady(cycle)]);

    // Assert
    assert_eq!(statuses(&batches[0]), Vec::new());
}

#[test]
fn should_warn_when_commit_runs_without_a_transaction() {
    // Arrange
    let sql = "COMMIT";

    // Act
    let batch = simple_batch("report-idle-commit", &[], sql);

    // Assert
    assert_eq!(
        notices(&batch),
        vec![notice_triple(
            "WARNING",
            "25P01",
            "there is no transaction in progress"
        )]
    );
    assert_eq!(command_tags(&batch), vec!["COMMIT".to_owned()]);
}

#[test]
fn should_warn_when_rollback_runs_without_a_transaction() {
    // Arrange
    let sql = "ROLLBACK";

    // Act
    let batch = simple_batch("report-idle-rollback", &[], sql);

    // Assert
    assert_eq!(
        notices(&batch),
        vec![notice_triple(
            "WARNING",
            "25P01",
            "there is no transaction in progress"
        )]
    );
    assert_eq!(command_tags(&batch), vec!["ROLLBACK".to_owned()]);
}

#[test]
fn should_warn_when_abort_runs_without_a_transaction() {
    // Arrange
    let sql = "ABORT";

    // Act
    let batch = simple_batch("report-idle-abort", &[], sql);

    // Assert
    assert_eq!(
        notices(&batch),
        vec![notice_triple(
            "WARNING",
            "25P01",
            "there is no transaction in progress"
        )]
    );
}

#[test]
fn should_not_warn_when_rollback_ends_an_open_transaction() {
    // Arrange
    let sql = "ROLLBACK";

    // Act
    let batch = simple_batch("report-open-rollback", &["BEGIN"], sql);

    // Assert
    assert_eq!(notices(&batch), Vec::new());
}

#[test]
fn should_notice_create_table_if_not_exists_for_an_existing_relation() {
    // Arrange
    let setup = ["CREATE TABLE report_t (id int)"];

    // Act
    let batch = simple_batch(
        "report-create-table-exists",
        &setup,
        "CREATE TABLE IF NOT EXISTS report_t (id int)",
    );

    // Assert
    assert_eq!(
        notices(&batch),
        vec![notice_triple(
            "NOTICE",
            "42P07",
            "relation \"report_t\" already exists, skipping"
        )]
    );
    assert_eq!(command_tags(&batch), vec!["CREATE TABLE".to_owned()]);
}

#[test]
fn should_not_notice_create_table_if_not_exists_for_a_new_relation() {
    // Arrange
    let sql = "CREATE TABLE IF NOT EXISTS report_new (id int)";

    // Act
    let batch = simple_batch("report-create-table-new", &[], sql);

    // Assert
    assert_eq!(notices(&batch), Vec::new());
}

#[test]
fn should_notice_create_index_if_not_exists_for_an_existing_index() {
    // Arrange
    let setup = [
        "CREATE TABLE report_ix (id int)",
        "CREATE INDEX report_ix_id ON report_ix (id)",
    ];

    // Act
    let batch = simple_batch(
        "report-create-index-exists",
        &setup,
        "CREATE INDEX IF NOT EXISTS report_ix_id ON report_ix (id)",
    );

    // Assert
    assert_eq!(
        notices(&batch),
        vec![notice_triple(
            "NOTICE",
            "42P07",
            "relation \"report_ix_id\" already exists, skipping"
        )]
    );
}

#[test]
fn should_notice_create_schema_if_not_exists_for_an_existing_schema() {
    // Arrange
    let setup = ["CREATE SCHEMA report_s"];

    // Act
    let batch = simple_batch(
        "report-create-schema-exists",
        &setup,
        "CREATE SCHEMA IF NOT EXISTS report_s",
    );

    // Assert
    assert_eq!(
        notices(&batch),
        vec![notice_triple(
            "NOTICE",
            "42P06",
            "schema \"report_s\" already exists, skipping"
        )]
    );
}

#[test]
fn should_notice_create_sequence_if_not_exists_for_an_existing_sequence() {
    // Arrange
    let setup = ["CREATE SEQUENCE report_q"];

    // Act
    let batch = simple_batch(
        "report-create-sequence-exists",
        &setup,
        "CREATE SEQUENCE IF NOT EXISTS report_q",
    );

    // Assert
    assert_eq!(
        notices(&batch),
        vec![notice_triple(
            "NOTICE",
            "42P07",
            "relation \"report_q\" already exists, skipping"
        )]
    );
}

const ZERO_COLUMN_SETUP: [&str; 2] = [
    "CREATE TABLE report_z (id int)",
    "INSERT INTO report_z VALUES (1), (2), (3)",
];

#[test]
fn should_describe_a_zero_column_select_with_an_empty_row_description() {
    // Arrange
    let sql = "SELECT FROM report_z";

    // Act
    let batch = simple_batch("report-zero-column-describe", &ZERO_COLUMN_SETUP, sql);

    // Assert
    let description = batch
        .iter()
        .find(|(tag, _)| *tag == b'T')
        .expect("RowDescription");
    assert_eq!(description.1, vec![0, 0]);
}

#[test]
fn should_return_empty_data_rows_for_a_zero_column_select() {
    // Arrange
    let sql = "SELECT FROM report_z";

    // Act
    let batch = simple_batch("report-zero-column-rows", &ZERO_COLUMN_SETUP, sql);

    // Assert
    assert_eq!(tags(&batch), "TDDDCZ");
    assert_eq!(command_tags(&batch), vec!["SELECT 3".to_owned()]);
}

#[test]
fn should_return_one_empty_row_for_a_bare_select() {
    // Arrange
    let sql = "SELECT";

    // Act
    let batch = simple_batch("report-bare-select", &[], sql);

    // Assert
    assert_eq!(tags(&batch), "TDCZ");
}

fn zero_column_extended(label: &str, frames: Vec<Vec<u8>>) -> Batch {
    let mut steps: Vec<Step> = ZERO_COLUMN_SETUP.iter().map(|sql| simple(sql)).collect();
    steps.push(Step::ThroughReady(frames));
    run_script(label, steps).pop().expect("extended batch")
}

#[test]
fn should_describe_a_zero_column_portal_with_an_empty_row_description() {
    // Arrange
    let frames = vec![
        wire::parse_frame("zero_statement", "SELECT FROM report_z"),
        wire::bind_frame("zero_portal", "zero_statement", &[]),
        wire::describe_portal_frame("zero_portal"),
        wire::sync_frame(),
    ];

    // Act
    let batch = zero_column_extended("report-zero-column-portal-describe", frames);

    // Assert
    assert_eq!(tags(&batch), "12TZ");
}

#[test]
fn should_execute_a_zero_column_portal_into_empty_data_rows() {
    // Arrange
    let frames = vec![
        wire::parse_frame("zero_statement", "SELECT FROM report_z"),
        wire::bind_frame("zero_portal", "zero_statement", &[]),
        wire::execute_frame("zero_portal"),
        wire::sync_frame(),
    ];

    // Act
    let batch = zero_column_extended("report-zero-column-portal-execute", frames);

    // Assert
    assert_eq!(tags(&batch), "12DDDCZ");
}

const ZERO_COLUMN_CURSOR_SETUP: [&str; 4] = [
    "CREATE TABLE report_z (id int)",
    "INSERT INTO report_z VALUES (1), (2), (3)",
    "BEGIN",
    "DECLARE zero_cursor CURSOR FOR SELECT FROM report_z",
];

fn error_code(batch: &Batch) -> String {
    let payload = &batch
        .iter()
        .find(|(tag, _)| *tag == b'E')
        .expect("ErrorResponse")
        .1;
    wire::parse_error_fields(payload)
        .into_iter()
        .find(|(key, _)| *key == 'C')
        .map(|(_, value)| value)
        .expect("SQLSTATE")
}

#[test]
fn should_fetch_empty_data_rows_from_a_zero_column_cursor() {
    // Arrange
    let sql = "FETCH ALL zero_cursor";

    // Act
    let batch = simple_batch("report-zero-column-fetch", &ZERO_COLUMN_CURSOR_SETUP, sql);

    // Assert
    assert_eq!(tags(&batch), "TDDDCZ");
    assert_eq!(command_tags(&batch), vec!["FETCH 3".to_owned()]);
}

#[test]
fn should_describe_an_empty_zero_column_fetch_with_an_empty_row_description() {
    // Arrange
    let sql = "FETCH 0 zero_cursor";

    // Act
    let batch = simple_batch(
        "report-zero-column-fetch-empty",
        &ZERO_COLUMN_CURSOR_SETUP,
        sql,
    );

    // Assert
    assert_eq!(tags(&batch), "TCZ");
}

#[test]
fn should_reject_select_distinct_without_a_projection_before_from() {
    // Arrange
    let sql = "SELECT DISTINCT FROM report_z";

    // Act
    let batch = simple_batch("report-distinct-from", &ZERO_COLUMN_SETUP, sql);

    // Assert
    assert_eq!(error_code(&batch), "42601");
}

#[test]
fn should_reject_a_bare_select_distinct_with_a_syntax_error() {
    // Arrange
    let sql = "SELECT DISTINCT";

    // Act
    let batch = simple_batch("report-bare-distinct", &[], sql);

    // Assert
    assert_eq!(error_code(&batch), "42601");
}

#[test]
fn should_reject_select_distinct_on_without_a_projection_before_from() {
    // Arrange
    let sql = "SELECT DISTINCT ON (id) FROM report_z";

    // Act
    let batch = simple_batch("report-distinct-on-from", &ZERO_COLUMN_SETUP, sql);

    // Assert
    assert_eq!(error_code(&batch), "42601");
}

#[test]
fn should_reject_a_bare_select_into_with_a_syntax_error() {
    // Arrange
    let sql = "SELECT INTO";

    // Act
    let batch = simple_batch("report-bare-select-into", &[], sql);

    // Assert
    assert_eq!(error_code(&batch), "42601");
}
