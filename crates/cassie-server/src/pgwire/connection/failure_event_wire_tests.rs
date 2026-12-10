use super::{
    bind_frame, configured_fixture, execute_frame, frontend_frame, handle_frame, parse_frame,
    tagged_frames,
};
use crate::config::{CassieRuntimeConfig, PgwireStatementFailureLogging};
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn bind_with_value(value: &str) -> Vec<u8> {
    let mut body = b"p\0source\0\0\0\0\x01".to_vec();
    body.extend_from_slice(&i32::try_from(value.len()).unwrap().to_be_bytes());
    body.extend_from_slice(value.as_bytes());
    body.extend_from_slice(&[0, 0]);
    frontend_frame(b'B', &body)
}

fn assert_sqlstate(output: &[u8], state: &str) {
    let frames = tagged_frames(output);
    let (_, body) = frames
        .iter()
        .find(|(tag, _)| *tag == b'E')
        .expect("error response");
    assert!(body
        .split(|byte| *byte == 0)
        .any(|field| field.strip_prefix(b"C") == Some(state.as_bytes())));
}

#[test]
fn should_capture_redacted_pgwire_statement_failures() {
    // Arrange
    let mut config = CassieRuntimeConfig::default();
    config.limits.pgwire_log_statement_failures = PgwireStatementFailureLogging::Enabled;
    config.limits.query_memory_budget_bytes = 256 * 1024;
    let (cassie, session, mut state) = configured_fixture(config);
    session.rollback_transaction();
    let pid = state.backend_registration.as_ref().unwrap().process_id();
    session.set_backend_pid(pid);
    seed_large_row(&cassie);
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&bytes);
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_writer(move || Capture(Arc::clone(&captured)))
        .finish();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // Act
    let (malformed, over_budget, bound_failures) = tracing::subscriber::with_default(
        subscriber,
        || {
            runtime.block_on(async {
                let mut awaiting = false;
                let malformed = handle_frame(
                    &cassie,
                    &mut state,
                    &frontend_frame(b'Q', b"SELECT 'sql_secret_marker\0"),
                    &mut awaiting,
                )
                .await;
                let over_budget = handle_frame(
                    &cassie,
                    &mut state,
                    &frontend_frame(b'Q', b"/*traceparent='00-0123456789abcdef0123456789abcdef-0123456789abcdef-01'*/ SELECT payload FROM wire_log_private\0"),
                    &mut awaiting,
                )
                .await;
                let parsed = handle_frame(
                    &cassie,
                    &mut state,
                    &parse_frame("SELECT $1::INT"),
                    &mut awaiting,
                )
                .await;
                assert!(tagged_frames(&parsed).iter().any(|(tag, _)| *tag == b'1'));
                let mut bound_failures = Vec::new();
                for value in ["bind_secret_marker", "other_bind_secret_marker"] {
                    bound_failures.push(
                        handle_frame(&cassie, &mut state, &bind_with_value(value), &mut awaiting)
                            .await,
                    );
                    handle_frame(
                        &cassie,
                        &mut state,
                        &frontend_frame(b'S', &[]),
                        &mut awaiting,
                    )
                    .await;
                }
                (malformed, over_budget, bound_failures)
            })
        },
    );

    // Assert
    assert_sqlstate(&malformed, "42601");
    assert_sqlstate(&over_budget, "54000");
    for failure in &bound_failures {
        assert_sqlstate(failure, "22P02");
    }
    let logs = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
    assert_redacted_events(&logs, pid);
}

#[test]
fn should_correlate_execute_failure_with_bound_trace() {
    // Arrange
    let mut config = CassieRuntimeConfig::default();
    config.limits.pgwire_log_statement_failures = PgwireStatementFailureLogging::Enabled;
    config.limits.query_memory_budget_bytes = 256 * 1024;
    let (cassie, session, mut state) = configured_fixture(config);
    session.rollback_transaction();
    seed_large_row(&cassie);
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&bytes);
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_max_level(tracing::Level::WARN)
        .with_writer(move || Capture(Arc::clone(&captured)))
        .finish();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // Act
    let execute_failure = tracing::subscriber::with_default(subscriber, || {
        runtime.block_on(async {
            let mut awaiting = false;
            let marker = frontend_frame(
                b'P',
                b"_cassie.traceparent\0/*traceparent='00-923456789abcdef0123456789abcdef0-a23456789abcdef0-01'*/\0\0\0",
            );
            for (frame, completion) in [
                (parse_frame("SELECT payload FROM wire_log_private"), b'1'),
                (marker, b'1'),
                (bind_frame(), b'2'),
            ] {
                let output = handle_frame(&cassie, &mut state, &frame, &mut awaiting).await;
                assert!(tagged_frames(&output).iter().any(|(tag, _)| *tag == completion));
            }
            handle_frame(&cassie, &mut state, &execute_frame(), &mut awaiting).await
        })
    });

    // Assert
    assert_sqlstate(&execute_failure, "54000");
    let logs = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
    let events = logs
        .lines()
        .filter(|line| line.contains("cassie::pgwire::statement_failure"))
        .collect::<Vec<_>>();
    assert_eq!(events.len(), 1, "{logs}");
    let event = events[0];
    assert!(event.contains("sqlstate=\"54000\""));
    assert!(event.contains("operation=\"execute\""));
    assert!(event.contains("phase=\"execute\""));
    assert!(event.contains("trace_id=923456789abcdef0123456789abcdef0"));
    assert!(event.contains("fingerprint="));
    for private in [
        "wire_log_private",
        "payload",
        "secret_marker",
        "a23456789abcdef0",
    ] {
        assert!(!event.contains(private), "{logs}");
    }
}

fn seed_large_row(cassie: &crate::Cassie) {
    let owner = cassie.create_session("root", None);
    cassie
        .execute_sql(
            &owner,
            "CREATE TABLE wire_log_private (id BIGINT, payload TEXT)",
            vec![],
        )
        .expect("table");
    cassie
        .midge
        .put_documents(
            "postgres.public.wire_log_private",
            vec![(
                Some("fixture-row".to_owned()),
                serde_json::json!({"id": 1, "payload": "row_secret_marker".repeat(32 * 1024)}),
            )],
        )
        .expect("seed");
}

fn assert_redacted_events(logs: &str, pid: i32) {
    let events = logs
        .lines()
        .filter(|line| line.contains("cassie::pgwire::statement_failure"))
        .collect::<Vec<_>>();
    assert_eq!(events.len(), 4, "{logs}");
    for event in &events {
        assert!(event.contains("elapsed_us="));
        assert!(event.contains(&format!("backend_pid={pid}")));
    }
    assert!(events[0].contains("sqlstate=\"42601\""));
    assert!(events[0].contains("phase=\"preflight\""));
    assert!(!events[0].contains("fingerprint="));
    assert!(events[1].contains("sqlstate=\"54000\""));
    assert!(events[1].contains("phase=\"execute\""));
    assert!(events[1].contains("trace_id=0123456789abcdef0123456789abcdef"));
    let fingerprint = |event: &str| {
        event
            .split_ascii_whitespace()
            .find_map(|field| field.strip_prefix("fingerprint="))
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    assert_eq!(fingerprint(events[2]), fingerprint(events[3]));
    assert!(!logs.contains("secret_marker"), "{logs}");
    assert!(!logs.contains("wire_log_private"), "{logs}");
}
