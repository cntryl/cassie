//! Visibility of an order and its application-owned SQL projector checkpoint.

use crate::support_pgwire as wire;
use crate::support_pgwire_cancel_session::{command_tag, ready_status, Frames};
use crate::support_sql;
use crate::support_temp_dirs::IsolatedDataDir;
use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const PAIR: &str = "SELECT o.status, c.last_event FROM orders o \
    JOIN projector_checkpoint c ON o.id = c.order_id WHERE o.id = 1";
const SHIP_ORDER: &str = "UPDATE orders SET status = 'shipped' WHERE id = 1";
const ADVANCE: &str = "UPDATE projector_checkpoint SET last_event = 11 WHERE order_id = 1";
const DEADLINE: Duration = Duration::from_secs(5);

fn run<F: std::future::Future>(work: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime")
        .block_on(work)
}

async fn connect(server: &wire::PgwireServer) -> TcpStream {
    let mut socket = TcpStream::connect(server.addr).await.expect("connect");
    let (mut reader, mut writer) = socket.split();
    wire::complete_startup(&mut reader, &mut writer).await;
    socket
}

async fn query(socket: &mut TcpStream, sql: &str) -> Frames {
    wire::write_frames(socket, vec![wire::simple_query_frame(sql)]).await;
    wire::read_frames_until_ready_within(socket, DEADLINE).await
}

async fn command(socket: &mut TcpStream, sql: &str, tag: &str, state: u8) {
    let frames = query(socket, sql).await;
    assert_eq!(wire::error_code(&frames), None, "{sql}: {frames:?}");
    assert_eq!(command_tag(&frames).as_deref(), Some(tag), "{sql}");
    assert_eq!(ready_status(&frames), Some(state), "{sql}");
}

async fn pair(socket: &mut TcpStream, state: u8) -> Vec<Vec<Option<String>>> {
    let frames = query(socket, PAIR).await;
    assert_eq!(wire::error_code(&frames), None, "{PAIR}: {frames:?}");
    assert_eq!(ready_status(&frames), Some(state));
    wire::data_rows(&frames)
}

fn expected(status: &str, event: &str) -> Vec<Vec<Option<String>>> {
    vec![vec![Some(status.to_owned()), Some(event.to_owned())]]
}

async fn start(cassie: Cassie) -> (wire::PgwireServer, TcpStream, TcpStream) {
    cassie.startup().expect("start Cassie");
    let server = wire::spawn_server(cassie).await;
    let mut writer = connect(&server).await;
    let reader = connect(&server).await;
    for (sql, tag) in [
        (
            "CREATE TABLE orders (id INT PRIMARY KEY, status TEXT NOT NULL)",
            "CREATE TABLE",
        ),
        (
            "CREATE TABLE projector_checkpoint (order_id INT PRIMARY KEY, last_event INT NOT NULL)",
            "CREATE TABLE",
        ),
        ("INSERT INTO orders VALUES (1, 'pending')", "INSERT 0 1"),
        (
            "INSERT INTO projector_checkpoint VALUES (1, 10)",
            "INSERT 0 1",
        ),
    ] {
        command(&mut writer, sql, tag, b'I').await;
    }
    (server, writer, reader)
}

async fn stage_pair(writer: &mut TcpStream) {
    command(writer, "BEGIN", "BEGIN", b'T').await;
    command(writer, SHIP_ORDER, "UPDATE 1", b'T').await;
    command(writer, ADVANCE, "UPDATE 1", b'T').await;
    assert_eq!(pair(writer, b'T').await, expected("shipped", "11"));
}

async fn close_connection(mut socket: TcpStream) {
    // A half-close sends EOF without a Terminate message. Wait until the backend
    // closes its end before using the other connection to inspect the result.
    socket.shutdown().await.expect("send EOF");
    let mut byte = [0];
    let count = tokio::time::timeout(DEADLINE, socket.read(&mut byte))
        .await
        .expect("backend close deadline")
        .expect("backend close");
    assert_eq!(count, 0);
}

#[test]
fn should_publish_the_projector_pair_at_the_reader_isolation_boundary() {
    // Arrange
    for (begin, after_commit) in [
        (
            "BEGIN ISOLATION LEVEL READ COMMITTED",
            expected("shipped", "11"),
        ),
        (
            "BEGIN ISOLATION LEVEL REPEATABLE READ",
            expected("pending", "10"),
        ),
    ] {
        run(async {
            let (server, mut writer, mut reader) =
                start(support_sql::new_in_memory_cassie().expect("memory fixture")).await;
            command(&mut reader, begin, "BEGIN", b'T').await;
            command(&mut writer, "BEGIN", "BEGIN", b'T').await;

            // Act
            command(&mut writer, SHIP_ORDER, "UPDATE 1", b'T').await;
            let half_staged = pair(&mut reader, b'T').await;
            command(&mut writer, ADVANCE, "UPDATE 1", b'T').await;
            let own = pair(&mut writer, b'T').await;
            let before = pair(&mut reader, b'T').await;
            command(&mut writer, "COMMIT", "COMMIT", b'I').await;
            let after = pair(&mut reader, b'T').await;
            command(&mut reader, "COMMIT", "COMMIT", b'I').await;
            let fresh = pair(&mut reader, b'I').await;

            // Assert
            assert_eq!(half_staged, expected("pending", "10"), "{begin}");
            assert_eq!(own, expected("shipped", "11"), "{begin}");
            assert_eq!(before, expected("pending", "10"), "{begin}");
            assert_eq!(after, after_commit, "{begin}");
            assert_eq!(fresh, expected("shipped", "11"), "{begin}");
            server.stop().await;
        });
    }
}

#[test]
fn should_discard_the_projector_pair_on_transaction_abort() {
    // Arrange
    run(async {
        let (server, mut writer, mut reader) =
            start(support_sql::new_in_memory_cassie().expect("memory fixture")).await;

        // Act
        stage_pair(&mut writer).await;
        command(&mut writer, "ROLLBACK", "ROLLBACK", b'I').await;
        let after_rollback = pair(&mut reader, b'I').await;
        stage_pair(&mut writer).await;
        close_connection(writer).await;

        // Assert
        assert_eq!(after_rollback, expected("pending", "10"));
        assert_eq!(pair(&mut reader, b'I').await, expected("pending", "10"));
        server.stop().await;
    });
}

#[test]
fn should_reopen_the_pair_committed_after_savepoint_recovery() {
    // Arrange
    let dir = IsolatedDataDir::new("projector-savepoint");
    let open = || {
        let config =
            support_sql::with_test_root_password(CassieRuntimeConfig::from_env().expect("config"));
        Cassie::new_local_with_data_dir_and_config(dir.path(), config).expect("local fixture")
    };
    run(async {
        let (server, mut writer, mut reader) = start(open()).await;
        command(&mut writer, "BEGIN", "BEGIN", b'T').await;
        command(&mut writer, SHIP_ORDER, "UPDATE 1", b'T').await;
        command(&mut writer, "SAVEPOINT shipped", "SAVEPOINT", b'T').await;

        // Act
        command(
            &mut writer,
            "UPDATE projector_checkpoint SET last_event = 99 WHERE order_id = 1",
            "UPDATE 1",
            b'T',
        )
        .await;
        let provisional = pair(&mut writer, b'T').await;
        let duplicate = query(&mut writer, "INSERT INTO orders VALUES (1, 'duplicate')").await;
        let blocked = query(&mut writer, PAIR).await;
        command(
            &mut writer,
            "ROLLBACK TO SAVEPOINT shipped",
            "ROLLBACK",
            b'T',
        )
        .await;
        let restored = pair(&mut writer, b'T').await;
        command(&mut writer, ADVANCE, "UPDATE 1", b'T').await;
        let before_commit = pair(&mut reader, b'I').await;
        command(&mut writer, "COMMIT", "COMMIT", b'I').await;
        let published = pair(&mut reader, b'I').await;

        // Assert
        assert_eq!(provisional, expected("shipped", "99"));
        for (frames, code) in [(&duplicate, "23505"), (&blocked, "25P02")] {
            assert_eq!(wire::error_code(frames).as_deref(), Some(code));
            assert_eq!(ready_status(frames), Some(b'E'));
            assert_eq!(command_tag(frames), None);
        }
        assert_eq!(restored, expected("shipped", "10"));
        assert_eq!(before_commit, expected("pending", "10"));
        assert_eq!(published, expected("shipped", "11"));
        close_connection(writer).await;
        close_connection(reader).await;
        server.stop().await;
    });
    run(async {
        let reopened = open();
        reopened.startup().expect("restart Cassie");
        let server = wire::spawn_server(reopened).await;
        let mut reader = connect(&server).await;
        assert_eq!(pair(&mut reader, b'I').await, expected("shipped", "11"));
        close_connection(reader).await;
        server.stop().await;
    });
}

const REBUILD_TABLE_CATALOG: &str =
    "SELECT count(*) FROM pg_catalog.pg_class WHERE relname = 'rebuild_items'";
const REBUILD_TABLE: &str = "CREATE TABLE repro.rebuild_items \
    (scope TEXT NOT NULL, item_id UUID NOT NULL, is_active BOOLEAN NOT NULL, \
     PRIMARY KEY (scope, item_id))";
const REBUILD_INDEX: &str =
    "CREATE INDEX rebuild_items_counts ON repro.rebuild_items USING column (scope, is_active)";
const REBUILD_COUNT: &str =
    "SELECT count(*) FROM repro.rebuild_items WHERE scope = 'east' AND is_active = true";
const REBUILD_COVERED: &str =
    "SELECT scope, is_active FROM repro.rebuild_items WHERE scope = 'east' AND is_active = true";

fn published_rebuild_index_id(cassie: &Cassie) -> Option<u64> {
    cassie
        .midge
        .get_index("repro.rebuild_items", "rebuild_items_counts")
        .expect("read published column index")
        .map(|index| index.storage_id().expect("column index storage identity"))
}

async fn scalar(socket: &mut TcpStream, sql: &str, state: u8) -> String {
    let frames = query(socket, sql).await;
    assert_eq!(wire::error_code(&frames), None, "{sql}: {frames:?}");
    assert_eq!(ready_status(&frames), Some(state), "{sql}");
    let rows = wire::data_rows(&frames);
    let [row] = rows.as_slice() else {
        panic!("{sql}: expected one row, got {rows:?}");
    };
    let [Some(value)] = row.as_slice() else {
        panic!("{sql}: expected one non-NULL value, got {row:?}");
    };
    value.clone()
}

async fn start_rebuild(cassie: &Cassie) -> (wire::PgwireServer, TcpStream, TcpStream) {
    cassie.startup().expect("start Cassie");
    let server = wire::spawn_server(cassie.clone()).await;
    let mut writer = connect(&server).await;
    let reader = connect(&server).await;
    command(&mut writer, "CREATE SCHEMA repro", "CREATE SCHEMA", b'I').await;
    (server, writer, reader)
}

async fn stage_rebuild(writer: &mut TcpStream) {
    command(writer, REBUILD_TABLE, "CREATE TABLE", b'T').await;
    command(writer, REBUILD_INDEX, "CREATE INDEX", b'T').await;
    command(
        writer,
        "INSERT INTO repro.rebuild_items VALUES \
            ('east', '10000000-0000-0000-0000-000000000001', true), \
            ('east', '10000000-0000-0000-0000-000000000002', false), \
            ('west', '10000000-0000-0000-0000-000000000003', true)",
        "INSERT 0 3",
        b'T',
    )
    .await;
}

#[test]
fn should_publish_a_new_projection_table_and_column_index_together() {
    // Arrange
    run(async {
        let cassie = support_sql::new_in_memory_cassie().expect("memory fixture");
        let (server, mut writer, mut reader) = start_rebuild(&cassie).await;

        // Act
        command(&mut writer, "BEGIN", "BEGIN", b'T').await;
        stage_rebuild(&mut writer).await;
        let owned_catalog = scalar(&mut writer, REBUILD_TABLE_CATALOG, b'T').await;
        let before_catalog = scalar(&mut reader, REBUILD_TABLE_CATALOG, b'I').await;
        let owned_count = scalar(&mut writer, REBUILD_COUNT, b'T').await;
        let before_index = published_rebuild_index_id(&cassie);
        command(&mut writer, "COMMIT", "COMMIT", b'I').await;
        let committed_catalog = scalar(&mut reader, REBUILD_TABLE_CATALOG, b'I').await;
        let committed_index = published_rebuild_index_id(&cassie);
        let committed_count = scalar(&mut reader, REBUILD_COUNT, b'I').await;
        let before = cassie.metrics();
        let covered = query(&mut reader, REBUILD_COVERED).await;
        let after = cassie.metrics();

        // Assert
        assert_eq!(owned_catalog, "1");
        assert_eq!(before_catalog, "0");
        assert_eq!(before_index, None);
        assert_eq!(owned_count, "1");
        assert_eq!(committed_catalog, "1");
        assert!(committed_index.is_some());
        assert_eq!(committed_count, "1");
        assert_eq!(wire::error_code(&covered), None, "{covered:?}");
        assert_eq!(wire::data_rows(&covered), expected("east", "t"));
        let scans_before = before["column_batches"]["scans"]
            .as_u64()
            .expect("scan metric");
        let scans_after = after["column_batches"]["scans"]
            .as_u64()
            .expect("scan metric");
        assert!(scans_after > scans_before, "expected a column index scan");
        server.stop().await;
    });
}

#[test]
fn should_discard_a_new_projection_table_and_column_index_on_rollback() {
    // Arrange
    run(async {
        let cassie = support_sql::new_in_memory_cassie().expect("memory fixture");
        let (server, mut writer, mut reader) = start_rebuild(&cassie).await;

        // Act
        command(&mut writer, "BEGIN", "BEGIN", b'T').await;
        stage_rebuild(&mut writer).await;
        command(&mut writer, "ROLLBACK", "ROLLBACK", b'I').await;
        let owned_catalog = scalar(&mut writer, REBUILD_TABLE_CATALOG, b'I').await;
        let reader_catalog = scalar(&mut reader, REBUILD_TABLE_CATALOG, b'I').await;
        let absent_table = query(&mut reader, REBUILD_COUNT).await;
        let absent_index = published_rebuild_index_id(&cassie);
        command(&mut writer, "BEGIN", "BEGIN", b'T').await;
        command(&mut writer, REBUILD_TABLE, "CREATE TABLE", b'T').await;
        command(&mut writer, REBUILD_INDEX, "CREATE INDEX", b'T').await;
        command(&mut writer, "COMMIT", "COMMIT", b'I').await;
        let recreated_count = scalar(&mut reader, REBUILD_COUNT, b'I').await;

        // Assert
        assert_eq!(owned_catalog, "0");
        assert_eq!(reader_catalog, "0");
        assert_eq!(wire::error_code(&absent_table).as_deref(), Some("42P01"));
        assert_eq!(absent_index, None);
        assert_eq!(recreated_count, "0");
        assert!(published_rebuild_index_id(&cassie).is_some());
        server.stop().await;
    });
}

#[test]
fn should_refuse_a_transactional_column_index_on_a_preexisting_table() {
    // Arrange
    run(async {
        let cassie = support_sql::new_in_memory_cassie().expect("memory fixture");
        let (server, mut writer, mut reader) = start_rebuild(&cassie).await;
        command(&mut writer, REBUILD_TABLE, "CREATE TABLE", b'I').await;
        command(&mut writer, "BEGIN", "BEGIN", b'T').await;

        // Act
        let refused = query(&mut writer, REBUILD_INDEX).await;
        command(&mut writer, "ROLLBACK", "ROLLBACK", b'I').await;

        // Assert
        assert_eq!(wire::error_code(&refused).as_deref(), Some("0A000"));
        assert_eq!(ready_status(&refused), Some(b'E'));
        assert_eq!(scalar(&mut reader, REBUILD_TABLE_CATALOG, b'I').await, "1");

        command(&mut writer, "BEGIN", "BEGIN", b'T').await;
        command(
            &mut writer,
            "ALTER TABLE repro.rebuild_items RENAME TO renamed_items",
            "ALTER TABLE",
            b'T',
        )
        .await;
        let renamed = query(
            &mut writer,
            "CREATE INDEX renamed_counts ON repro.renamed_items USING column (is_active)",
        )
        .await;
        command(&mut writer, "ROLLBACK", "ROLLBACK", b'I').await;
        assert_eq!(wire::error_code(&renamed).as_deref(), Some("0A000"));
        assert_eq!(ready_status(&renamed), Some(b'E'));
        assert_eq!(scalar(&mut reader, REBUILD_TABLE_CATALOG, b'I').await, "1");
        server.stop().await;
    });
}

#[test]
fn should_replace_the_old_projection_table_and_column_index_on_rebuild() {
    // Arrange
    run(async {
        let cassie = support_sql::new_in_memory_cassie().expect("memory fixture");
        let (server, mut writer, mut reader) = start_rebuild(&cassie).await;
        command(&mut writer, REBUILD_TABLE, "CREATE TABLE", b'I').await;
        command(&mut writer, REBUILD_INDEX, "CREATE INDEX", b'I').await;
        command(
            &mut writer,
            "INSERT INTO repro.rebuild_items VALUES \
             ('west', '10000000-0000-0000-0000-000000000099', false)",
            "INSERT 0 1",
            b'I',
        )
        .await;
        let all_rows = "SELECT count(*) FROM repro.rebuild_items";
        let old_index = published_rebuild_index_id(&cassie).expect("existing column index");

        // Act
        command(&mut writer, "BEGIN", "BEGIN", b'T').await;
        command(
            &mut writer,
            "DROP TABLE repro.rebuild_items",
            "DROP TABLE",
            b'T',
        )
        .await;
        stage_rebuild(&mut writer).await;
        let before = scalar(&mut reader, all_rows, b'I').await;
        let before_filtered = scalar(&mut reader, REBUILD_COUNT, b'I').await;
        let before_index = published_rebuild_index_id(&cassie);
        command(&mut writer, "COMMIT", "COMMIT", b'I').await;
        let after = scalar(&mut reader, all_rows, b'I').await;
        let after_filtered = scalar(&mut reader, REBUILD_COUNT, b'I').await;
        let after_index = published_rebuild_index_id(&cassie).expect("replacement column index");

        // Assert
        assert_eq!(before, "1");
        assert_eq!(before_filtered, "0");
        assert_eq!(before_index, Some(old_index));
        assert_eq!(after, "3");
        assert_eq!(after_filtered, "1");
        assert_ne!(after_index, old_index);
        server.stop().await;
    });
}

async fn extended_create_rebuild_index(writer: &mut TcpStream) -> Frames {
    wire::write_frames(
        writer,
        vec![
            wire::parse_frame("", REBUILD_INDEX),
            wire::bind_frame("", "", &[]),
            wire::execute_frame(""),
            wire::sync_frame(),
        ],
    )
    .await;
    wire::read_frames_until_ready_within(writer, DEADLINE).await
}

#[test]
fn should_restore_the_new_table_without_its_extended_column_index_at_savepoint() {
    // Arrange
    run(async {
        let cassie = support_sql::new_in_memory_cassie().expect("memory fixture");
        let (server, mut writer, mut reader) = start_rebuild(&cassie).await;
        command(&mut writer, "BEGIN", "BEGIN", b'T').await;
        command(&mut writer, REBUILD_TABLE, "CREATE TABLE", b'T').await;
        command(&mut writer, "SAVEPOINT table_only", "SAVEPOINT", b'T').await;

        // Act
        let explain = format!("EXPLAIN {REBUILD_COVERED}");
        let first_index = extended_create_rebuild_index(&mut writer).await;
        let created_plan = scalar(&mut writer, &explain, b'T').await;
        command(&mut writer, "ROLLBACK TO table_only", "ROLLBACK", b'T').await;
        let restored = scalar(&mut writer, REBUILD_TABLE_CATALOG, b'T').await;
        let restored_plan = scalar(&mut writer, &explain, b'T').await;
        let recreated_index = extended_create_rebuild_index(&mut writer).await;
        command(&mut writer, "COMMIT", "COMMIT", b'I').await;
        let published = scalar(&mut reader, REBUILD_TABLE_CATALOG, b'I').await;

        // Assert
        for frames in [first_index, recreated_index] {
            assert_eq!(wire::error_code(&frames), None, "{frames:?}");
            assert_eq!(command_tag(&frames).as_deref(), Some("CREATE INDEX"));
            assert_eq!(ready_status(&frames), Some(b'T'));
        }
        let index_field = format!(
            "column_batch_index={}.repro.rebuild_items_counts",
            cassie.default_database()
        );
        assert!(created_plan
            .split_ascii_whitespace()
            .any(|field| field == index_field));
        assert!(
            restored_plan.contains("column_batch_index=none"),
            "{restored_plan}"
        );
        assert_eq!(restored, "1");
        assert_eq!(published, "1");
        assert!(published_rebuild_index_id(&cassie).is_some());
        server.stop().await;
    });
}
