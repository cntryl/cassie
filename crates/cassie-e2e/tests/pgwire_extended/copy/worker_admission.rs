//! `COPY ... TO STDOUT` and `COPY ... FROM STDIN ... WHERE` wait for a query
//! worker like any other statement.
use cassie::app::Cassie;

use super::single_worker::{
    block_on, queued_statements_become, queues_for_a_worker, send_cancel, Connection, Frames,
    SHORT_TIMEOUT,
};
use super::support_pgwire as support;

const SETUP: [&str; 2] = [
    "CREATE TABLE copied_rows (id INT)",
    "INSERT INTO copied_rows (id) VALUES (1), (2), (3)",
];

const EXPORT: &str = "COPY copied_rows TO STDOUT";

const FILTERED_IMPORT: &str = "COPY copied_rows (id) FROM STDIN WHERE id > 10";

/// The SQLSTATE or the command tag of one `COPY`, and the rows it sent out.
#[derive(Debug, PartialEq, Eq)]
struct Answer {
    code: Option<String>,
    command: Option<String>,
    rows: usize,
}

fn completed(command: &str, rows: usize) -> Answer {
    Answer {
        code: None,
        command: Some(command.to_string()),
        rows,
    }
}

fn refused(code: &str) -> Answer {
    Answer {
        code: Some(code.to_string()),
        command: None,
        rows: 0,
    }
}

fn summary(frames: &[(u8, Vec<u8>)]) -> Answer {
    Answer {
        code: support::error_code(frames),
        command: frames
            .iter()
            .find(|(tag, _)| *tag == b'C')
            .map(|(_, payload)| {
                String::from_utf8_lossy(payload)
                    .trim_end_matches('\0')
                    .to_string()
            }),
        rows: frames.iter().filter(|(tag, _)| *tag == b'd').count(),
    }
}

async fn start() -> (Cassie, support::PgwireServer, Connection) {
    super::single_worker::start(&SETUP).await
}

async fn send_export(connection: &mut Connection) {
    connection
        .send(vec![support::simple_query_frame(EXPORT)])
        .await;
}

/// Starts the import and waits until the server asks for its rows.
async fn open_import(connection: &mut Connection) {
    connection
        .send(vec![support::simple_query_frame(FILTERED_IMPORT)])
        .await;
    let frames = connection.read_to(b"G").await;
    assert_eq!(support::error_code(&frames), None, "{frames:?}");
}

/// Uploads two rows that pass the filter and one that does not.
async fn send_import_rows(connection: &mut Connection) {
    connection
        .send(vec![
            support::copy_data_frame(b"11\n12\n5\n"),
            support::copy_done_frame(),
        ])
        .await;
}

async fn stored_ids(connection: &mut Connection) -> usize {
    let frames: Frames = connection.statement("SELECT id FROM copied_rows").await;
    support::data_rows(&frames).len()
}

#[test]
fn should_complete_an_export_given_workers_freed_while_it_waits() {
    // Arrange
    let scenario = async {
        let (cassie, server, mut connection) = start().await;
        let held = cassie.runtime().try_begin_running_query().expect("worker");

        // Act
        send_export(&mut connection).await;
        let queued = queues_for_a_worker(&cassie, &mut connection).await;
        drop(held);
        let export = connection.ready().await;
        server.stop().await;
        (queued, summary(&export))
    };

    let (queued, export) = block_on(scenario);

    // Assert
    assert!(
        queued,
        "COPY answered while every worker was busy: {export:?}"
    );
    assert_eq!(export, completed("COPY 3", 3));
}

#[test]
fn should_complete_a_filtered_import_given_workers_freed_while_it_waits() {
    // Arrange
    let scenario = async {
        let (cassie, server, mut connection) = start().await;
        open_import(&mut connection).await;
        let held = cassie.runtime().try_begin_running_query().expect("worker");

        // Act
        send_import_rows(&mut connection).await;
        let queued = queues_for_a_worker(&cassie, &mut connection).await;
        drop(held);
        let import = connection.ready().await;
        let stored = stored_ids(&mut connection).await;
        server.stop().await;
        (queued, summary(&import), stored)
    };

    let (queued, import, stored) = block_on(scenario);

    // Assert
    assert!(
        queued,
        "COPY answered while every worker was busy: {import:?}"
    );
    assert_eq!(import, completed("COPY 2", 0));
    assert_eq!(stored, 5);
}

#[test]
fn should_time_out_an_export_given_no_free_worker() {
    // Arrange
    let scenario = async {
        let (cassie, server, mut connection) = start().await;
        connection.statement(SHORT_TIMEOUT).await;
        let held = cassie.runtime().try_begin_running_query().expect("worker");

        // Act
        send_export(&mut connection).await;
        let export = connection.ready().await;
        drop(held);
        server.stop().await;
        summary(&export)
    };

    let export = block_on(scenario);

    // Assert
    assert_eq!(export, refused("57014"));
}

#[test]
fn should_time_out_a_filtered_import_given_no_free_worker() {
    // Arrange
    let scenario = async {
        let (cassie, server, mut connection) = start().await;
        connection.statement(SHORT_TIMEOUT).await;
        open_import(&mut connection).await;
        let held = cassie.runtime().try_begin_running_query().expect("worker");

        // Act
        send_import_rows(&mut connection).await;
        let import = connection.ready().await;
        drop(held);
        let stored = stored_ids(&mut connection).await;
        server.stop().await;
        (summary(&import), stored)
    };

    let (import, stored) = block_on(scenario);

    // Assert
    assert_eq!(import, refused("57014"));
    assert_eq!(stored, 3);
}

#[test]
fn should_stop_waiting_for_a_worker_given_a_canceled_export() {
    // Arrange
    let scenario = async {
        let (cassie, server, mut connection) = start().await;
        let held = cassie.runtime().try_begin_running_query().expect("worker");

        // Act
        send_export(&mut connection).await;
        let queued = queues_for_a_worker(&cassie, &mut connection).await;
        send_cancel(&server, connection.backend).await;
        let export = connection.ready().await;
        drop(held);
        server.stop().await;
        (queued, summary(&export))
    };

    let (queued, export) = block_on(scenario);

    // Assert
    assert!(
        queued,
        "COPY answered while every worker was busy: {export:?}"
    );
    assert_eq!(export, refused("57014"));
}

#[test]
fn should_stop_waiting_for_a_worker_given_a_canceled_filtered_import() {
    // Arrange
    let scenario = async {
        let (cassie, server, mut connection) = start().await;
        open_import(&mut connection).await;
        let held = cassie.runtime().try_begin_running_query().expect("worker");

        // Act
        send_import_rows(&mut connection).await;
        let queued = queues_for_a_worker(&cassie, &mut connection).await;
        send_cancel(&server, connection.backend).await;
        let import = connection.ready().await;
        drop(held);
        let stored = stored_ids(&mut connection).await;
        server.stop().await;
        (queued, summary(&import), stored)
    };

    let (queued, import, stored) = block_on(scenario);

    // Assert
    assert!(
        queued,
        "COPY answered while every worker was busy: {import:?}"
    );
    assert_eq!(import, refused("57014"));
    assert_eq!(stored, 3);
}

#[test]
fn should_stop_waiting_for_a_worker_given_a_disconnected_export() {
    // Arrange
    let scenario = async {
        let (cassie, server, mut connection) = start().await;
        let held = cassie.runtime().try_begin_running_query().expect("worker");

        // Act
        send_export(&mut connection).await;
        let queued = queues_for_a_worker(&cassie, &mut connection).await;
        drop(connection);
        let left = queued_statements_become(&cassie, 0).await;
        drop(held);
        server.stop().await;
        (queued, left)
    };

    let (queued, left) = block_on(scenario);

    // Assert
    assert!(queued, "COPY answered while every worker was busy");
    assert!(left, "COPY still waits for a worker after its client left");
}
