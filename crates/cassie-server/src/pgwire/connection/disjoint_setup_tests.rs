//! Concurrent Simple Query DDL for the same table name in two independent schemas.

use super::{
    handle_simple_query, write_parameter_statuses, Cassie, CassieRuntimeConfig, ConnectionStep,
    HandshakeState, PgwireTransport, SessionState,
};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

const SQL: &str = "CREATE INDEX IF NOT EXISTS validation_version ON validation_reads (version_id)";

async fn create_index(cassie: &Arc<Cassie>, schema: &str, output: &mut (impl AsyncWrite + Unpin)) {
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
        .write_i32(i32::try_from(SQL.len() + 5).unwrap())
        .await
        .unwrap();
    client.write_all(SQL.as_bytes()).await.unwrap();
    client.write_u8(0).await.unwrap();
    let transport = crate::transport::TimedWriteTransport::new(
        PgwireTransport::Plain(stream),
        Duration::from_secs(10),
    );
    let (reader, _) = tokio::io::split(transport);
    let step = handle_simple_query(
        Arc::clone(cassie),
        cassie.runtime(),
        &mut BufReader::new(reader),
        output,
        &mut state,
    )
    .await;
    assert!(matches!(
        step,
        ConnectionStep::Continue(HandshakeState::Ready)
    ));
}

#[test]
fn should_publish_disjoint_indexes_when_standalone_schema_setups_overlap() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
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
        let (mut first_output, mut first_reader) = tokio::io::duplex(1);

        // Act
        let first_query = async {
            create_index(&cassie, "run_a", &mut first_output).await;
            drop(first_output);
        };
        let overlap = async {
            // Reading one byte leaves the first CommandComplete frame in flight while B publishes.
            let tag = first_reader.read_u8().await.unwrap();
            assert_eq!(tag, b'C', "first response must reach CommandComplete");
            let mut second = Vec::new();
            create_index(&cassie, "run_b", &mut second).await;
            let mut first = vec![tag];
            first_reader.read_to_end(&mut first).await.unwrap();
            (first, second)
        };
        let ((), (first, second)) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(first_query, overlap)
        })
        .await
        .expect("independent schema initializers should both finish");

        // Assert
        for (schema, bytes) in [("run_a", first), ("run_b", second)] {
            // Exactly one CommandComplete, then ReadyForQuery in idle state.
            assert_eq!(
                bytes.as_slice(),
                b"C\0\0\0\x11CREATE INDEX\0Z\0\0\0\x05I",
                "{schema}: {}",
                String::from_utf8_lossy(&bytes)
            );
            assert!(
                cassie
                    .catalog
                    .get_index(&format!("{schema}.validation_reads"), "validation_version")
                    .is_some(),
                "missing index in {schema}"
            );
        }
    });
}
