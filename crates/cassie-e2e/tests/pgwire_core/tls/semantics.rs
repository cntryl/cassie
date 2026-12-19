use std::sync::Arc;
use std::time::Duration;

use cassie::config::CassieRuntimeConfig;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::support_pgwire as support;
use super::support_tls_rotation::{
    connect_with_expected_leaf, generate_tls_identity, TlsIdentityFiles,
};

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

async fn connect_tls(
    address: std::net::SocketAddr,
    certificate: rustls::pki_types::CertificateDer<'static>,
) -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
    let mut socket = tokio::net::TcpStream::connect(address)
        .await
        .expect("connect pgwire");
    socket
        .write_all(&[0, 0, 0])
        .await
        .expect("fragmented SSLRequest prefix");
    tokio::task::yield_now().await;
    socket
        .write_all(&[8, 4, 210, 22, 47])
        .await
        .expect("fragmented SSLRequest suffix");
    let mut response = [0_u8; 1];
    socket
        .read_exact(&mut response)
        .await
        .expect("SSL response");
    assert_eq!(response, *b"S");
    connect_with_expected_leaf(socket, certificate).await
}

#[test]
fn should_preserve_pgwire_sessions_during_tls_file_rotation() {
    // Arrange
    let original = generate_tls_identity();
    let replacement = generate_tls_identity();
    let files = TlsIdentityFiles::new("pgwire-tls-rotation", &original);
    runtime().block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let address = listener.local_addr().expect("listener address");
        let config = CassieRuntimeConfig {
            password: crate::support_sql::test_root_password().to_owned(),
            pgwire_tls_cert_file: Some(files.certificate.to_string_lossy().into_owned()),
            pgwire_tls_key_file: Some(files.key.to_string_lossy().into_owned()),
            pgwire_tls_refresh_interval_ms: 0,
            ..CassieRuntimeConfig::default()
        };
        let shutdown = Arc::new(cassie::shutdown::Shutdown::new());
        let server = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
            listener,
            Arc::new(cassie),
            config,
            Arc::clone(&shutdown),
        ));

        // Act
        let frames = tokio::time::timeout(Duration::from_secs(15), async {
            let established = connect_tls(address, original.cert.der().clone()).await;
            let (mut reader, mut writer) = tokio::io::split(established);
            support::complete_startup(&mut reader, &mut writer).await;
            files.install(&replacement);
            drop(connect_tls(address, replacement.cert.der().clone()).await);

            // An original signing key paired with the replacement certificate
            // must leave the previously served replacement identity in place.
            std::fs::write(&files.key, original.signing_key.serialize_pem()).unwrap();
            drop(connect_tls(address, replacement.cert.der().clone()).await);
            files.install(&original);
            drop(connect_tls(address, original.cert.der().clone()).await);

            writer
                .write_all(&support::simple_query_frame("SELECT 1"))
                .await
                .unwrap();
            support::read_frames_until_ready(&mut reader).await
        })
        .await
        .expect("TLS rotation connections finish");

        // Assert
        assert!(frames.iter().any(|(tag, _)| *tag == b'D'));
        assert_eq!(
            frames.last().map(|frame| frame.1.as_slice()),
            Some(b"I".as_slice())
        );
        shutdown.request();
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    });
}

#[test]
fn should_execute_pgwire_query_over_negotiated_tls() {
    // Arrange
    let data_path = support::data_dir("tls-query");
    let tls_path = std::env::temp_dir().join(format!("cassie-pgwire-tls-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tls_path).expect("TLS directory");
    let certificate_path = tls_path.join("cert.pem");
    let key_path = tls_path.join("key.pem");
    let identity =
        rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).expect("TLS identity");
    std::fs::write(&certificate_path, identity.cert.pem()).expect("certificate fixture");
    std::fs::write(&key_path, identity.signing_key.serialize_pem()).expect("key fixture");

    runtime().block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let address = listener.local_addr().expect("listener address");
        let config = CassieRuntimeConfig {
            password: crate::support_sql::test_root_password().to_owned(),
            pgwire_tls_cert_file: Some(certificate_path.to_string_lossy().to_string()),
            pgwire_tls_key_file: Some(key_path.to_string_lossy().to_string()),
            ..CassieRuntimeConfig::default()
        };
        let shutdown = Arc::new(cassie::shutdown::Shutdown::new());
        let server = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
            listener,
            Arc::new(cassie),
            config,
            shutdown.clone(),
        ));

        let tls = connect_tls(address, identity.cert.der().clone()).await;
        let (mut reader, mut writer) = tokio::io::split(tls);

        // Act
        support::complete_startup(&mut reader, &mut writer).await;
        writer
            .write_all(&support::simple_query_frame("SELECT 1 AS value"))
            .await
            .expect("query frame");
        let query = support::read_frames_until_ready(&mut reader).await;

        // Assert
        assert!(query.iter().any(|(tag, _)| *tag == b'D'));
        assert_eq!(
            query.last().map(|frame| frame.1.as_slice()),
            Some(b"I".as_slice())
        );

        shutdown.request();
        server.await.expect("server task").expect("server shutdown");
    });

    let _ = std::fs::remove_dir_all(data_path);
    let _ = std::fs::remove_dir_all(tls_path);
}

#[test]
fn should_cancel_active_query_over_required_tls_when_session_capacity_is_full() {
    // Arrange
    let data_path = support::data_dir("tls-cancel");
    let tls_path = std::env::temp_dir().join(format!("cassie-pgwire-tls-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tls_path).expect("TLS directory");
    let certificate_path = tls_path.join("cert.pem");
    let key_path = tls_path.join("key.pem");
    let identity =
        rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).expect("TLS identity");
    std::fs::write(&certificate_path, identity.cert.pem()).expect("certificate fixture");
    std::fs::write(&key_path, identity.signing_key.serialize_pem()).expect("key fixture");

    runtime().block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let listener = tokio::net::TcpListener::bind("0.0.0.0:0")
            .await
            .expect("bind listener");
        let port = listener.local_addr().expect("listener address").port();
        let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let mut config = CassieRuntimeConfig {
            password: crate::support_sql::test_root_password().to_owned(),
            pgwire_tls_cert_file: Some(certificate_path.to_string_lossy().to_string()),
            pgwire_tls_key_file: Some(key_path.to_string_lossy().to_string()),
            ..CassieRuntimeConfig::default()
        };
        config.limits.pgwire_max_connections = 1;
        let cassie = Arc::new(cassie);
        let server = tokio::spawn(cassie::pgwire::server::run_with_listener(
            listener,
            Arc::clone(&cassie),
            config,
        ));
        let query_tls = connect_tls(address, identity.cert.der().clone()).await;
        let (mut query_reader, mut query_writer) = tokio::io::split(query_tls);
        let (process_id, secret_key) =
            support::complete_startup_with_backend_key(&mut query_reader, &mut query_writer).await;
        let (_pause_guard, selected, resume) =
            cassie_runtime::controls::test_pause::sleep::pause_next_query_at_sleep_entry();
        query_writer
            .write_all(&support::simple_query_frame("SELECT pg_sleep(30)"))
            .await
            .unwrap();
        tokio::task::spawn_blocking(move || {
            selected.recv_timeout(std::time::Duration::from_secs(5))
        })
        .await
        .unwrap()
        .unwrap();

        // Act
        let mut rejected_tls = connect_tls(address, identity.cert.der().clone()).await;
        rejected_tls
            .write_all(&support::startup_frame("root", "postgres"))
            .await
            .unwrap();
        let rejected = support::read_wire_frame(&mut rejected_tls).await;
        let mut wrong_tls = connect_tls(address, identity.cert.der().clone()).await;
        wrong_tls
            .write_all(&support::cancel_request_frame(
                process_id,
                secret_key.wrapping_add(1),
            ))
            .await
            .unwrap();
        let mut wrong_response = Vec::new();
        wrong_tls.read_to_end(&mut wrong_response).await.unwrap();
        let canceled_by_wrong_key = cassie
            .runtime()
            .pgwire_query_is_canceled_for_test(process_id);
        let mut cancel_tls = connect_tls(address, identity.cert.der().clone()).await;
        cancel_tls
            .write_all(&support::cancel_request_frame(process_id, secret_key))
            .await
            .expect("TLS cancel request");
        cancel_tls.shutdown().await.expect("close cancel request");
        let mut cancel_response = Vec::new();
        cancel_tls.read_to_end(&mut cancel_response).await.unwrap();
        resume.send(()).unwrap();
        let frames = support::read_frames_until_ready(&mut query_reader).await;

        // Assert
        assert_eq!(rejected.0, b'E');
        assert!(support::parse_error_fields(&rejected.1)
            .iter()
            .any(|(tag, value)| *tag == 'C' && value == "53300"));
        assert!(wrong_response.is_empty() && cancel_response.is_empty());
        assert_eq!(canceled_by_wrong_key, Some(false));
        assert!(frames
            .iter()
            .filter(|(tag, _)| *tag == b'E')
            .any(|(_, payload)| support::parse_error_fields(payload)
                .iter()
                .any(|(tag, value)| *tag == 'C' && value == "57014")));

        server.abort();
        let _ = server.await;
    });

    let _ = std::fs::remove_dir_all(data_path);
    let _ = std::fs::remove_dir_all(tls_path);
}

#[test]
fn should_reject_invalid_pgwire_tls_identity_before_listening() {
    // Arrange
    let data_path = support::data_dir("tls-invalid-identity");

    runtime().block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("cassie");
        cassie.startup().expect("startup");
        let config = CassieRuntimeConfig {
            pgwire_tls_cert_file: Some("/tmp/cassie-missing-pgwire-cert.pem".to_string()),
            pgwire_tls_key_file: Some("/tmp/cassie-missing-pgwire-key.pem".to_string()),
            ..CassieRuntimeConfig::default()
        };

        // Act
        let error =
            cassie::pgwire::server::run("127.0.0.1:0".to_string(), Arc::new(cassie), config)
                .await
                .expect_err("invalid TLS identity must fail startup");

        // Assert
        assert!(error.to_string().contains("pgwire TLS"));
        assert!(error.to_string().contains("file not found"));
    });

    let _ = std::fs::remove_dir_all(data_path);
}
