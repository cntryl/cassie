//! Concurrent Simple Query DDL for the same table name in two independent schemas.

use super::{
    handle_simple_query, write_parameter_statuses, Cassie, CassieRuntimeConfig, ConnectionStep,
    HandshakeState, PgwireTransport, SessionState,
};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

async fn execute_setup(
    cassie: &Arc<Cassie>,
    schema: &str,
    sql: &str,
    output: &mut (impl AsyncWrite + Unpin),
) {
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(&session, &format!("SET search_path TO {schema}"), vec![])
        .unwrap();
    let mut state = SessionState::new(&cassie.runtime().limits());
    state.parameter_statuses = write_parameter_statuses(&mut tokio::io::sink(), &session)
        .await
        .unwrap();
    state.backend_registration = Some(cassie.runtime().register_pgwire_backend());
    state.session = Some(session);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (stream, _) = listener.accept().await.unwrap();
    client.write_u8(b'Q').await.unwrap();
    client
        .write_i32(i32::try_from(sql.len() + 5).unwrap())
        .await
        .unwrap();
    client.write_all(sql.as_bytes()).await.unwrap();
    client.write_u8(0).await.unwrap();
    let transport = crate::transport::TimedWriteTransport::new(
        PgwireTransport::Plain {
            socket: stream,
            prefix: [0; 8],
            prefix_len: 0,
            position: 0,
            read_error: None,
        },
        Duration::from_secs(10),
    );
    let (reader, _) = tokio::io::split(transport);
    let step = Box::pin(handle_simple_query(
        Arc::clone(cassie),
        cassie.runtime(),
        &mut BufReader::new(reader),
        output,
        &mut state,
    ))
    .await;
    assert!(matches!(
        step,
        ConnectionStep::Continue(HandshakeState::Ready)
    ));
}

fn fixture() -> Arc<Cassie> {
    let cassie =
        Arc::new(Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap());
    cassie.startup().unwrap();
    let setup = cassie.create_session("root", None);
    for schema in ["run_a", "run_b"] {
        cassie
            .execute_sql(&setup, &format!("CREATE SCHEMA {schema}"), vec![])
            .unwrap();
        cassie
            .execute_sql(
                &setup,
                &format!("CREATE TABLE {schema}.validation_reads (version_id TEXT)"),
                vec![],
            )
            .unwrap();
    }
    cassie
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

async fn overlap(cassie: &Arc<Cassie>, sql: &str) -> [Vec<u8>; 2] {
    let (mut first_output, mut first_reader) = tokio::io::duplex(1);
    let first_query = async {
        Box::pin(execute_setup(cassie, "run_a", sql, &mut first_output)).await;
        drop(first_output);
    };
    let overlap = async {
        // Reading one byte leaves the first CommandComplete frame in flight while B publishes.
        let tag = first_reader.read_u8().await.unwrap();
        assert_eq!(tag, b'C', "first response must reach CommandComplete");
        let mut second = Vec::new();
        Box::pin(execute_setup(cassie, "run_b", sql, &mut second)).await;
        let mut first = vec![tag];
        first_reader.read_to_end(&mut first).await.unwrap();
        [first, second]
    };
    let ((), responses) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(first_query, overlap)
    })
    .await
    .expect("independent schema initializers should both finish");
    responses
}

fn assert_completions(responses: [Vec<u8>; 2], expected: &[u8]) {
    for (schema, bytes) in ["run_a", "run_b"].into_iter().zip(responses) {
        assert_eq!(
            bytes,
            expected,
            "{schema}: {}",
            String::from_utf8_lossy(&bytes)
        );
    }
}

#[test]
fn should_publish_disjoint_indexes_when_standalone_schema_setups_overlap() {
    // Arrange
    let cassie = fixture();

    // Act
    let responses = runtime().block_on(overlap(
        &cassie,
        "CREATE INDEX IF NOT EXISTS validation_version ON validation_reads (version_id)",
    ));

    // Assert
    assert_completions(responses, b"C\0\0\0\x11CREATE INDEX\0Z\0\0\0\x05I");
    for schema in ["run_a", "run_b"] {
        assert!(cassie
            .catalog
            .get_index(&format!("{schema}.validation_reads"), "validation_version")
            .is_some());
    }
}

#[test]
fn should_publish_compound_column_additions_when_standalone_schema_setups_overlap() {
    // Arrange
    let cassie = fixture();

    // Act
    let responses = runtime().block_on(overlap(
        &cassie,
        "ALTER TABLE validation_reads ADD COLUMN IF NOT EXISTS status TEXT, \
         ADD COLUMN IF NOT EXISTS ticks BIGINT",
    ));

    // Assert
    assert_completions(responses, b"C\0\0\0\x10ALTER TABLE\0Z\0\0\0\x05I");
    for schema in ["run_a", "run_b"] {
        let relation = cassie
            .catalog
            .get_schema(&format!("{schema}.validation_reads"))
            .expect("published table");
        let fields: Vec<_> = relation
            .fields
            .iter()
            .map(|field| field.name.as_str())
            .collect();
        assert_eq!(fields, ["version_id", "status", "ticks"]);
    }
}
