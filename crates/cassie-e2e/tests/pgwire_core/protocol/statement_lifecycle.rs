//! Portal/statement lifetimes, aborted-transaction gating, and name-error text.
use super::support_pgwire as pgwire;

use std::time::Duration;

use pgwire::*;

type Frames = Vec<(u8, Vec<u8>)>;

fn field(frames: &Frames, kind: char) -> Option<String> {
    frames
        .iter()
        .find(|(tag, _)| *tag == b'E')
        .and_then(|(_, payload)| {
            parse_error_fields(payload)
                .into_iter()
                .find_map(|(field, value)| (field == kind).then_some(value))
        })
}

fn tags(frames: &Frames) -> String {
    frames.iter().map(|(tag, _)| char::from(*tag)).collect()
}

/// Writes each cycle as one client write and reads its answer through `ReadyForQuery`.
/// Returns every cycle's frames and the protocol-error counter delta.
fn run_script(cycles: Vec<Vec<Vec<u8>>>) -> (Vec<Frames>, u64) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let counter = |cassie: &cassie::app::Cassie| {
            cassie.metrics()["pgwire"]["protocol_errors_total"]
                .as_u64()
                .unwrap_or_default()
        };
        let before = counter(&cassie);
        let server = spawn_server(cassie.clone()).await;
        let mut socket = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("connect pgwire");
        let (mut reader, mut writer) = socket.split();
        complete_startup(&mut reader, &mut writer).await;
        let mut answers = Vec::new();
        for cycle in cycles {
            write_frames(&mut writer, cycle).await;
            answers.push(read_frames_until_ready_within(&mut reader, Duration::from_secs(5)).await);
        }
        let delta = counter(&cassie) - before;
        server.stop().await;
        (answers, delta)
    })
}

fn q(sql: &str) -> Vec<Vec<u8>> {
    vec![simple_query_frame(sql)]
}

fn assert_selected_one(frames: &Frames) {
    assert!(error_code(frames).is_none(), "unexpected error");
    assert_eq!(data_rows(frames), vec![vec![Some("1".to_string())]]);
}

#[test]
fn should_keep_bound_portal_executable_after_its_statement_is_closed() {
    // Arrange
    let script = vec![
        q("BEGIN"),
        vec![
            parse_frame("ps", "SELECT 1"),
            bind_frame("pp", "ps", &[]),
            close_statement_frame("ps"),
            execute_frame("pp"),
            sync_frame(),
        ],
    ];

    // Act
    let (answers, _) = run_script(script);

    // Assert
    assert_selected_one(&answers[1]);
}

#[test]
fn should_keep_bound_portal_executable_after_unnamed_statement_is_reparsed() {
    // Arrange
    let script = vec![
        q("BEGIN"),
        vec![
            parse_frame("", "SELECT 1"),
            bind_frame("pu", "", &[]),
            parse_frame("", "SELECT 2"),
            execute_frame("pu"),
            sync_frame(),
        ],
    ];

    // Act
    let (answers, _) = run_script(script);

    // Assert
    assert_selected_one(&answers[1]);
}

#[test]
fn should_keep_bound_portal_executable_after_sql_deallocate() {
    // Arrange
    let script = vec![
        q("BEGIN"),
        vec![
            parse_frame("dx", "SELECT 1"),
            bind_frame("dp", "dx", &[]),
            sync_frame(),
        ],
        q("DEALLOCATE dx"),
        vec![execute_frame("dp"), sync_frame()],
    ];

    // Act
    let (answers, _) = run_script(script);

    // Assert
    assert_selected_one(&answers[3]);
}

/// Prepares statement `pre`, aborts a transaction, then runs `step` as one cycle.
fn run_in_aborted_transaction(step: Vec<Vec<u8>>) -> Frames {
    let script = vec![
        vec![parse_frame("pre", "SELECT 1"), sync_frame()],
        q("BEGIN"),
        q("SELECT 1/0"),
        step,
    ];
    let (mut answers, _) = run_script(script);
    answers.pop().expect("step answer")
}

#[test]
fn should_reject_parse_in_aborted_transaction() {
    // Arrange
    let step = vec![parse_frame("fp", "SELECT 1"), sync_frame()];

    // Act
    let answer = run_in_aborted_transaction(step);

    // Assert
    assert_eq!(error_code(&answer).as_deref(), Some("25P02"));
}

#[test]
fn should_reject_bind_in_aborted_transaction() {
    // Arrange
    let step = vec![bind_frame("bp", "pre", &[]), sync_frame()];

    // Act
    let answer = run_in_aborted_transaction(step);

    // Assert
    assert_eq!(error_code(&answer).as_deref(), Some("25P02"));
}

#[test]
fn should_reject_describe_statement_in_aborted_transaction() {
    // Arrange
    let step = vec![describe_statement_frame("pre"), sync_frame()];

    // Act
    let answer = run_in_aborted_transaction(step);

    // Assert
    assert_eq!(error_code(&answer).as_deref(), Some("25P02"));
}

#[test]
fn should_allow_close_statement_in_aborted_transaction() {
    // Arrange
    let step = vec![close_statement_frame("pre"), sync_frame()];

    // Act
    let answer = run_in_aborted_transaction(step);

    // Assert
    assert_eq!(tags(&answer), "3Z");
}

#[test]
fn should_allow_empty_parse_in_aborted_transaction() {
    // Arrange
    let step = vec![parse_frame("fe", ""), sync_frame()];

    // Act
    let answer = run_in_aborted_transaction(step);

    // Assert
    assert_eq!(tags(&answer), "1Z");
}

#[test]
fn should_reject_describe_portal_in_aborted_transaction() {
    // Arrange
    let script = vec![
        q("BEGIN"),
        vec![
            parse_frame("dq", "SELECT 1"),
            bind_frame("dpq", "dq", &[]),
            sync_frame(),
        ],
        q("SELECT 1/0"),
        vec![describe_portal_frame("dpq"), sync_frame()],
    ];

    // Act
    let (answers, _) = run_script(script);

    // Assert
    assert_eq!(error_code(&answers[3]).as_deref(), Some("25P02"));
}

#[test]
fn should_reject_multiple_commands_in_parse_with_sqlstate_42601() {
    // Arrange
    let script = vec![vec![parse_frame("ms", "SELECT 1;SELECT 2"), sync_frame()]];

    // Act
    let (answers, _) = run_script(script);

    // Assert
    assert_eq!(error_code(&answers[0]).as_deref(), Some("42601"));
    assert_eq!(
        field(&answers[0], 'M').as_deref(),
        Some("cannot insert multiple commands into a prepared statement")
    );
}

#[test]
fn should_name_missing_portal_like_postgresql_without_protocol_error() {
    // Arrange
    let script = vec![vec![execute_frame("pp"), sync_frame()]];

    // Act
    let (answers, protocol_errors) = run_script(script);

    // Assert
    assert_eq!(error_code(&answers[0]).as_deref(), Some("34000"));
    assert_eq!(
        field(&answers[0], 'M').as_deref(),
        Some("portal \"pp\" does not exist")
    );
    assert_eq!(protocol_errors, 0);
}

#[test]
fn should_name_missing_prepared_statement_like_postgresql_without_protocol_error() {
    // Arrange
    let script = vec![vec![bind_frame("x", "s1", &[]), sync_frame()]];

    // Act
    let (answers, protocol_errors) = run_script(script);

    // Assert
    assert_eq!(error_code(&answers[0]).as_deref(), Some("26000"));
    assert_eq!(
        field(&answers[0], 'M').as_deref(),
        Some("prepared statement \"s1\" does not exist")
    );
    assert_eq!(protocol_errors, 0);
}

#[test]
fn should_report_parameter_status_before_ready_for_query_after_set_in_extended_batch() {
    // Arrange
    let script = vec![vec![
        parse_frame("", "SET application_name = 'zz'"),
        bind_frame("", "", &[]),
        execute_frame(""),
        sync_frame(),
    ]];

    // Act
    let (answers, _) = run_script(script);

    // Assert
    assert_eq!(tags(&answers[0]), "12CSZ");
}

#[test]
fn should_keep_named_portal_bound_from_unnamed_statement_after_simple_query() {
    // Arrange
    let script = vec![
        q("BEGIN"),
        vec![
            parse_frame("", "SELECT 1"),
            bind_frame("np", "", &[]),
            sync_frame(),
        ],
        q("SELECT 5"),
        vec![execute_frame("np"), sync_frame()],
    ];

    // Act
    let (answers, _) = run_script(script);

    // Assert
    assert_selected_one(&answers[3]);
}

#[test]
fn should_reject_bind_of_empty_statement_in_aborted_transaction() {
    // Arrange
    let script = vec![
        vec![parse_frame("pre_empty", ""), sync_frame()],
        q("BEGIN"),
        q("SELECT 1/0"),
        vec![bind_frame("bp", "pre_empty", &[]), sync_frame()],
    ];

    // Act
    let (answers, _) = run_script(script);

    // Assert
    assert_eq!(error_code(&answers[3]).as_deref(), Some("25P02"));
}

/// Binds and describes a portal over `dt.b`, optionally closes its statement,
/// retypes the column, then executes the portal.
fn execute_after_column_retype(close_statement: bool) -> Frames {
    let mut after_describe = vec![sync_frame()];
    if close_statement {
        after_describe.insert(0, close_statement_frame("s"));
    }
    let script = vec![
        q("CREATE TABLE dt (a int PRIMARY KEY, b int)"),
        q("INSERT INTO dt VALUES (1, 2)"),
        q("BEGIN"),
        vec![
            parse_frame("s", "SELECT b FROM dt"),
            bind_frame("p", "s", &[]),
            describe_portal_frame("p"),
            sync_frame(),
        ],
        after_describe,
        q("ALTER TABLE dt ALTER COLUMN b TYPE text USING b::text"),
        vec![execute_frame("p"), sync_frame()],
    ];
    let (mut answers, _) = run_script(script);
    answers.pop().expect("execute answer")
}

#[test]
fn should_reject_result_type_change_for_portal_after_its_statement_is_closed() {
    // Arrange
    let close_statement = true;

    // Act
    let answer = execute_after_column_retype(close_statement);

    // Assert
    assert_eq!(error_code(&answer).as_deref(), Some("0A000"));
}

#[test]
fn should_reject_result_type_change_for_portal_while_its_statement_is_open() {
    // Arrange
    let close_statement = false;

    // Act
    let answer = execute_after_column_retype(close_statement);

    // Assert
    assert_eq!(error_code(&answer).as_deref(), Some("0A000"));
}
