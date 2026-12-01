use super::support_pgwire as pgwire_support;

use cassie::app::Cassie;
use cassie::types::{DataType, FieldSchema, Schema};
use pgwire_support::{bind_frame_with_formats, data_dir, startup_frame};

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

#[test]
fn should_report_plan_cache_metrics() {
    // Arrange
    let path = data_dir("plan_cache_metrics");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        let collection = "metrics_plan_cache_docs";
        let schema = Schema {
            fields: vec![FieldSchema {
                name: "title".to_string(),
                data_type: DataType::Text,
                nullable: true,
            }],
        };
        cassie
            .midge
            .create_collection(collection, schema.clone())
            .unwrap();
        cassie.register_collection(
            collection,
            schema
                .fields
                .iter()
                .map(|field| (field.name.clone(), field.data_type.clone()))
                .collect(),
        );
        cassie
            .midge
            .put_document(
                collection,
                Some("doc-1".to_string()),
                serde_json::json!({"title": "alpha"}),
            )
            .unwrap();

        let session = cassie.create_session("tester", None);

        // Act
        let first = cassie
            .execute_sql(
                &session,
                "SELECT title FROM metrics_plan_cache_docs WHERE title = 'alpha'",
                vec![],
            )
            .unwrap();
        let second = cassie
            .execute_sql(
                &session,
                "SELECT title FROM metrics_plan_cache_docs WHERE title = 'alpha'",
                vec![],
            )
            .unwrap();
        let metrics = cassie.metrics();

        // Assert
        assert_eq!(first.rows().len(), 1);
        assert_eq!(second.rows().len(), 1);
        assert_eq!(metrics["plan_cache"]["misses"].as_u64(), Some(1));
        assert_eq!(metrics["plan_cache"]["hits"].as_u64(), Some(1));
        assert!(
            metrics["plan_cache"]["entries"]
                .as_u64()
                .unwrap_or_default()
                >= 1
        );

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_track_protocol_errors_for_invalid_bind_format_code() {
    // Arrange
    let path = data_dir("pgwire_protocol_errors");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let mut config = cassie::config::CassieRuntimeConfig::from_env().expect("runtime config");
        crate::support_sql::test_root_password().clone_into(&mut config.password);
        let cassie = Cassie::new_in_memory_with_config(config.clone()).unwrap();
        cassie.startup().unwrap();
        let before_protocol_errors = cassie.metrics()["pgwire"]["protocol_errors_total"]
            .as_u64()
            .unwrap_or_default();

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

        let mut socket = tokio::net::TcpStream::connect(addr)
            .await
            .expect("connect pgwire");
        let (read_half, mut write_half) = socket.split();
        let mut reader = tokio::io::BufReader::new(read_half);
        let startup = startup_frame("root", "postgres");
        tokio::io::AsyncWriteExt::write_all(&mut write_half, &startup)
            .await
            .expect("startup write");

        let auth_frame = read_auth_frame(&mut reader).await;
        assert_eq!(
            auth_frame.0, b'R',
            "startup should return an authentication response"
        );
        let auth_code = i32::from_be_bytes(
            auth_frame.2[..4]
                .try_into()
                .expect("authentication request code"),
        );
        assert_eq!(
            auth_code, 3,
            "configured listener should request a password"
        );
        tokio::io::AsyncWriteExt::write_all(
            &mut write_half,
            &password_frame(crate::support_sql::test_root_password()),
        )
        .await
        .expect("password write");
        tokio::io::AsyncWriteExt::flush(&mut write_half)
            .await
            .expect("password flush");
        let auth_ok = read_auth_frame(&mut reader).await;
        assert_eq!(auth_ok.0, b'R', "password should return auth response");
        assert_eq!(
            i32::from_be_bytes(auth_ok.2[..4].try_into().expect("authentication ok code"),),
            0,
            "password authentication should complete"
        );
        let startup_ready = read_until_ready(&mut reader).await;
        assert_eq!(startup_ready, vec![b'I']);

        // Act
        tokio::io::AsyncWriteExt::write_all(
            &mut write_half,
            &bind_frame_with_formats("portal", "missing", &[9], &[], &[]),
        )
        .await
        .expect("bind write");
        tokio::io::AsyncWriteExt::flush(&mut write_half)
            .await
            .expect("flush");
        let response = read_wire_frame(&mut reader).await;
        assert_eq!(response.0, b'E', "bind should return an error frame");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        drop(socket);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let metrics = cassie.metrics();

        // Assert
        assert_eq!(
            metrics["pgwire"]["protocol_errors_total"]
                .as_u64()
                .unwrap_or_default()
                - before_protocol_errors,
            1,
            "invalid bind format code should count as a protocol error"
        );

        server.abort();
        let _ = server.await;
        let _ = std::fs::remove_dir_all(path);
    });
}
