//! `COPY ... TO STDOUT`, and loading its output again: each test shows the right
//! behavior.

use crate::support_pgwire as wire;
use crate::support_waiting_sessions::{Frames, WaitingSession};
use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use serde_json::json;
use std::future::Future;

const ROWS: usize = 512;

fn run<Output>(scenario: impl Future<Output = Output>) -> Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("wire runtime")
        .block_on(scenario)
}

fn server_with_budget(query_memory_budget_bytes: usize) -> Cassie {
    let mut config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    config.limits.query_memory_budget_bytes = query_memory_budget_bytes;
    let cassie = Cassie::new_in_memory_with_config(config).expect("in-memory fixture");
    cassie.startup().expect("fixture startup");
    cassie
}

async fn accept(session: &mut WaitingSession, sql: &str) -> Frames {
    let frames = session.run(sql).await;
    assert_eq!(wire::error_code(&frames), None, "{sql}");
    frames
}

/// Refs #2086. The table holds about 1 MiB under a budget of 256 KiB.
#[test]
fn should_export_a_table_that_is_larger_than_the_query_memory_budget() {
    // Arrange
    let cassie = server_with_budget(256 * 1024);

    // Act
    let (code, exported) = run(async {
        let addr = wire::spawn_server(cassie.clone()).await.addr;
        let mut session = WaitingSession::connect(addr).await;
        accept(&mut session, "CREATE TABLE exported (payload TEXT)").await;
        let table = crate::support_sql::canonical_test_collection(&cassie, "exported");
        let rows = (0..ROWS)
            .map(|row| {
                let payload = format!("{row:04}-{}", "x".repeat(2048));
                (Some(format!("row-{row:04}")), json!({ "payload": payload }))
            })
            .collect();
        cassie
            .midge
            .put_fresh_documents(&table, rows)
            .expect("seed rows");
        let frames = session.run("COPY exported TO STDOUT").await;
        let exported = frames.iter().filter(|(tag, _)| *tag == b'd').count();
        (wire::error_code(&frames), exported)
    });

    // Assert
    assert_eq!((code, exported), (None, ROWS));
}

/// Refs #2086.
#[test]
fn should_export_the_staged_projection_in_the_requested_column_order() {
    // Arrange
    let cassie = server_with_budget(256 * 1024);

    // Act
    let frames = run(async {
        let addr = wire::spawn_server(cassie.clone()).await.addr;
        let mut session = WaitingSession::connect(addr).await;
        accept(
            &mut session,
            "CREATE TABLE t (id INT PRIMARY KEY, body TEXT)",
        )
        .await;
        accept(&mut session, "INSERT INTO t VALUES (1, 'old')").await;
        accept(&mut session, "BEGIN").await;
        accept(&mut session, "UPDATE t SET body = 'a,b' WHERE id = 1").await;
        let frames = accept(
            &mut session,
            "COPY t (body, id) TO STDOUT (FORMAT CSV, HEADER)",
        )
        .await;
        accept(&mut session, "ROLLBACK").await;
        frames
    });

    // Assert
    let data = frames
        .iter()
        .filter(|(tag, _)| *tag == b'd')
        .flat_map(|(_, data)| data.iter().copied())
        .collect::<Vec<_>>();
    assert_eq!(data, b"body,id\n\"a,b\",1\n");
}

/// The data of `COPY source TO STDOUT` in `format`, loaded into `target`.
async fn reload(session: &mut WaitingSession, format: &str, target: &str) {
    let export = format!("COPY source TO STDOUT (FORMAT {format})");
    let data = accept(session, &export)
        .await
        .into_iter()
        .filter(|(tag, _)| *tag == b'd')
        .flat_map(|(_, payload)| payload)
        .collect::<Vec<_>>();
    let load = format!("COPY {target} FROM STDIN (FORMAT {format})");
    session
        .send(vec![
            wire::simple_query_frame(&load),
            wire::copy_data_frame(&data),
            wire::copy_done_frame(),
        ])
        .await;
    let frames = session.answer().await;
    assert_eq!(wire::error_code(&frames), None, "{load}");
}

/// Refs #2540.
#[test]
fn should_load_its_own_export_of_multidimensional_arrays_in_every_format() {
    for format in ["text", "csv", "binary"] {
        // Arrange
        let cassie = server_with_budget(64 * 1024 * 1024);
        let columns = "(id INT PRIMARY KEY, v INT[], w TEXT[], n NUMERIC[])";

        // Act
        let (source, loaded) = run(async {
            let addr = wire::spawn_server(cassie.clone()).await.addr;
            let mut session = WaitingSession::connect(addr).await;
            accept(&mut session, &format!("CREATE TABLE source {columns}")).await;
            accept(&mut session, &format!("CREATE TABLE loaded {columns}")).await;
            accept(
                &mut session,
                "INSERT INTO source VALUES \
                 (1, '{{1,NULL},{3,4}}', '{{a,NULL},{\"b,c\",d}}', '{{1.50,2},{NULL,4}}'), \
                 (2, '{{{1,2},{3,4}},{{5,6},{7,8}}}', '{{{a},{b}},{{c},{d}}}', \
                 '{{{1.5},{2}},{{3},{4}}}')",
            )
            .await;
            reload(&mut session, format, "loaded").await;
            let read = |table: &str| format!("SELECT id, v, w, n FROM {table} ORDER BY id");
            let source = wire::data_rows(&accept(&mut session, &read("source")).await);
            let loaded = wire::data_rows(&accept(&mut session, &read("loaded")).await);
            (source, loaded)
        });

        // Assert
        assert_eq!(source.len(), 2, "{format}");
        assert_eq!(loaded, source, "{format}");
    }
}
