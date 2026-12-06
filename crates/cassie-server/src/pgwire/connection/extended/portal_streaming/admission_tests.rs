use std::future::{poll_fn, Future};
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use super::{
    execute_streaming_portal_page, streamable_portal_query, Arc, Cassie, PortalExecution,
    PreparedStatement, SessionState, StreamingPortalPageRequest,
};
use crate::app::CassieSession;
use crate::config::CassieRuntimeConfig;
use crate::pgwire::protocol::Portal;
use crate::types::Value;

fn view_portal_fixture() -> (Arc<Cassie>, CassieSession, PreparedStatement) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.max_query_workers = 1;
    let cassie = Arc::new(Cassie::new_in_memory_with_config(config).expect("memory Cassie"));
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", None);
    for sql in [
        "CREATE TABLE startup_rows (id INT)",
        "INSERT INTO startup_rows VALUES (7), (8)",
        "CREATE VIEW startup_view AS SELECT id FROM startup_rows",
    ] {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("fixture SQL");
    }
    let sql = "SELECT id FROM startup_view";
    let parsed = cassie
        .parse_statement_for_session(Some(&session), sql)
        .expect("portal SELECT");
    let prepared = PreparedStatement {
        id: 1,
        name: "view_read".into(),
        query: sql.into(),
        sql_fingerprint: crate::runtime::sql_fingerprint(&parsed),
        parsed: Some(Arc::new(parsed)),
        parameter_count: 0,
        parameter_types: Vec::new().into(),
        described: true,
        memory: None,
    };
    (cassie, session, prepared)
}

#[test]
fn should_wait_for_worker_before_materializing_a_streaming_portal_fallback() {
    // Arrange
    let (cassie, session, prepared) = view_portal_fixture();
    let name = "fallback";
    let runtime = cassie.runtime();
    let mut state = SessionState::new(&runtime.limits());
    state.backend_registration = Some(runtime.register_pgwire_backend());
    let portal = Portal {
        name: name.into(),
        statement_name: prepared.name.to_string(),
        prepared_id: prepared.id,
        params: Vec::new(),
        parameter_memory: Vec::new(),
        result_formats: Vec::new(),
        described: true,
        suspended: None,
        completed_command: None,
    };
    let execution = PortalExecution::from(&portal);
    state.portals.insert(name.to_owned(), portal);
    assert!(streamable_portal_query(&prepared, 1));
    let held = runtime
        .try_begin_running_query()
        .expect("sole worker permit");
    let worker_starts = |operation| {
        runtime
            .snapshot()
            .pgwire
            .blocking_started_total
            .get(operation)
            .copied()
            .unwrap_or(0)
    };
    let initial = worker_starts("pgwire_extended_query");
    let mut frames = Vec::new();

    // Act
    let (started_while_held, result) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let mut request = pin!(execute_streaming_portal_page(
                Arc::clone(&cassie),
                &mut frames,
                StreamingPortalPageRequest {
                    state: &mut state,
                    session: &session,
                    portal_name: name,
                    portal: &execution,
                    prepared: &prepared,
                    max_rows: 1,
                    rows_emitted: 0,
                    cancellation: None,
                },
            ));
            let first = poll_fn(|context| Poll::Ready(request.as_mut().poll(context))).await;
            let started_while_held = worker_starts("pgwire_extended_query") - initial;
            drop(held);
            let result = match first {
                Poll::Pending => tokio::time::timeout(Duration::from_secs(5), request)
                    .await
                    .expect("worker hung"),
                Poll::Ready(result) => result,
            };
            (started_while_held, result)
        });

    // Assert
    assert_eq!(started_while_held, 0);
    assert_eq!(worker_starts("pgwire_extended_query"), initial + 1);
    assert!(result.is_ok(), "fallback page completed");
    assert!(frames.starts_with(b"D\0\0\0\x0b\0\x01\0\0\0\x01"));
    assert!(frames.ends_with(b"s\0\0\0\x04"));
    let suspended = state.portals[name]
        .suspended
        .as_ref()
        .expect("materialized remaining row");
    assert!(!suspended.streaming);
    assert_eq!(suspended.row_offset, 1);
    assert_eq!(suspended.result.row_count(), 2);
    assert!(suspended.result.rows().contains(&vec![Value::Int64(7)]));
    assert!(suspended.result.rows().contains(&vec![Value::Int64(8)]));
}
