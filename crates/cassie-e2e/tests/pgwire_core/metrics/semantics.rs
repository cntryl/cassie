use super::support_pgwire as pgwire_support;

use std::net::SocketAddr;

use cassie::app::Cassie;
use cassie::catalog::canonical_relation_name;
use cassie::config::CassieRuntimeConfig;
use cassie::types::{DataType, FieldSchema, Schema};
use pgwire_support::{data_dir, simple_query_frame, startup_frame};

type WireFrame = (u8, Vec<u8>);
type PgwireServer = tokio::task::JoinHandle<Result<(), cassie_runtime::CassieError>>;

fn password_frame(password: &str) -> Vec<u8> {
    pgwire_support::password_message(password)
}

async fn read_auth_frame(
    reader: &mut tokio::io::BufReader<tokio::net::tcp::ReadHalf<'_>>,
) -> (u8, i32, Vec<u8>) {
    let mut header = [0u8; 5];
    tokio::io::AsyncReadExt::read_exact(reader, &mut header)
        .await
        .expect("read auth frame header");

    let tag = header[0];
    let len = i32::from_be_bytes(header[1..].try_into().expect("auth frame length"));
    let mut payload =
        vec![0u8; usize::try_from(len - 4).expect("non-negative auth payload length")];
    tokio::io::AsyncReadExt::read_exact(reader, &mut payload)
        .await
        .expect("read auth frame payload");

    (tag, len, payload)
}

async fn read_wire_frame(
    reader: &mut tokio::io::BufReader<tokio::net::tcp::ReadHalf<'_>>,
) -> (u8, Vec<u8>) {
    pgwire_support::read_wire_frame(reader).await
}

async fn read_until_ready(
    reader: &mut tokio::io::BufReader<tokio::net::tcp::ReadHalf<'_>>,
) -> Vec<u8> {
    pgwire_support::read_until_ready(reader).await
}

fn seed_pgwire_metrics_collection(cassie: &Cassie) {
    let collection = canonical_relation_name("postgres", "public", "pgwire_metrics_docs");
    let schema = Schema {
        fields: vec![FieldSchema {
            name: "title".to_string(),
            data_type: DataType::Text,
            nullable: true,
        }],
    };

    cassie
        .midge
        .create_collection(&collection, schema.clone())
        .unwrap();
    cassie.catalog.register_collection(
        &collection,
        schema
            .fields
            .iter()
            .map(|field| (field.name.clone(), field.data_type.clone()))
            .collect(),
    );
    cassie
        .midge
        .put_document(
            &collection,
            Some("doc-1".to_string()),
            serde_json::json!({"title": "alpha"}),
        )
        .unwrap();
}

async fn spawn_pgwire_metrics_server(
    cassie: &Cassie,
    config: CassieRuntimeConfig,
) -> (SocketAddr, PgwireServer) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind listener");
    let addr = listener.local_addr().expect("listener address");
    drop(listener);

    let server = tokio::spawn(cassie::pgwire::server::run(
        addr.to_string(),
        std::sync::Arc::new(cassie.clone()),
        config,
    ));
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    (addr, server)
}

async fn run_pgwire_metrics_query(addr: SocketAddr) -> Vec<WireFrame> {
    let mut socket = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect pgwire");
    let (read_half, mut write_half) = socket.split();
    let mut reader = tokio::io::BufReader::new(read_half);

    let startup = startup_frame("root", "postgres");
    tokio::io::AsyncWriteExt::write_all(&mut write_half, &startup)
        .await
        .expect("startup write");

    let auth = read_auth_frame(&mut reader).await;
    assert_eq!(
        auth.0, b'R',
        "startup should return an authentication frame"
    );
    assert_eq!(
        i32::from_be_bytes(auth.2[0..4].try_into().expect("auth payload")),
        3,
        "startup should request a cleartext password"
    );
    tokio::io::AsyncWriteExt::write_all(
        &mut write_half,
        &password_frame(crate::support_sql::test_root_password()),
    )
    .await
    .expect("password write");
    tokio::io::AsyncWriteExt::flush(&mut write_half)
        .await
        .expect("flush password");
    let auth_ok = read_auth_frame(&mut reader).await;
    assert_eq!(auth_ok.0, b'R', "password should return an auth response");
    assert_eq!(
        i32::from_be_bytes(auth_ok.2[0..4].try_into().expect("auth payload")),
        0,
        "password auth should succeed"
    );
    let startup_ready = read_until_ready(&mut reader).await;
    assert_eq!(startup_ready, vec![b'I']);

    tokio::io::AsyncWriteExt::write_all(
        &mut write_half,
        &simple_query_frame("SELECT title FROM pgwire_metrics_docs ORDER BY title"),
    )
    .await
    .expect("query write");
    tokio::io::AsyncWriteExt::flush(&mut write_half)
        .await
        .expect("flush");

    read_ready_frames(&mut reader).await
}

async fn read_ready_frames(
    reader: &mut tokio::io::BufReader<tokio::net::tcp::ReadHalf<'_>>,
) -> Vec<WireFrame> {
    let mut frames = Vec::new();
    loop {
        let frame = read_wire_frame(reader).await;
        let tag = frame.0;
        frames.push(frame);
        if tag == b'Z' {
            return frames;
        }
    }
}

fn assert_pgwire_query_frames(frames: &[WireFrame]) {
    assert!(
        frames.iter().any(|frame| frame.0 == b'T'),
        "pgwire query should return a row description frame"
    );
    assert!(
        frames.iter().any(|frame| frame.0 == b'D'),
        "pgwire query should return a data row frame"
    );
    assert!(frames.iter().any(|frame| frame.0 == b'C'));
    assert!(frames.iter().any(|frame| frame.0 == b'Z'));
}

fn assert_pgwire_metrics(metrics: &serde_json::Value) {
    assert_eq!(
        metrics["pgwire"]["sessions_started_total"].as_u64(),
        Some(1)
    );
    assert_eq!(metrics["pgwire"]["auth_ok_total"].as_u64(), Some(1));
    assert_eq!(metrics["pgwire"]["simple_queries_total"].as_u64(), Some(1));
    assert_eq!(metrics["pgwire"]["active_sessions"].as_u64(), Some(0));
    assert_eq!(metrics["pgwire"]["prepared_statements"].as_u64(), Some(0));
}

#[test]
fn should_record_pgwire_connection_metrics() {
    // Arrange
    let path = data_dir("session_messages");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let mut config = CassieRuntimeConfig::from_env().expect("runtime config");
        crate::support_sql::test_root_password().clone_into(&mut config.password);
        let cassie = Cassie::new_in_memory_with_config(config.clone()).unwrap();
        cassie.startup().unwrap();
        seed_pgwire_metrics_collection(&cassie);
        let (addr, server) = spawn_pgwire_metrics_server(&cassie, config).await;

        // Act
        let frames = run_pgwire_metrics_query(addr).await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let metrics = cassie.metrics();

        // Assert
        assert_pgwire_query_frames(&frames);
        assert_pgwire_metrics(&metrics);

        server.abort();
        let _ = server.await;
        let _ = std::fs::remove_dir_all(path);
    });
}
