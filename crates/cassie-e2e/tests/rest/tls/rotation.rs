use std::sync::Arc;
use std::time::Duration;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::shutdown::Shutdown;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::client::TlsStream;

use super::support_tls_rotation::{
    connect_with_expected_leaf, generate_tls_identity, TlsIdentityFiles,
};

#[test]
fn should_preserve_rest_connections_during_tls_file_rotation() {
    // Arrange
    let original = generate_tls_identity();
    let replacement = generate_tls_identity();
    let files = TlsIdentityFiles::new("rest-tls-rotation", &original);
    let config = crate::support_sql::with_test_root_password(CassieRuntimeConfig {
        rest_tls_cert_file: Some(files.certificate.to_string_lossy().into_owned()),
        rest_tls_key_file: Some(files.key.to_string_lossy().into_owned()),
        rest_tls_refresh_interval_ms: 0,
        ..CassieRuntimeConfig::default()
    });

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let cassie = Cassie::new_in_memory_with_config(config).expect("cassie");
            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind listener");
            let address = listener.local_addr().expect("listener address");
            let shutdown = Arc::new(Shutdown::new());
            let server = tokio::spawn(cassie::rest::router::run_with_listener_and_shutdown(
                listener,
                cassie,
                Arc::clone(&shutdown),
            ));

            // Act
            let status = tokio::time::timeout(Duration::from_secs(15), async {
                let connect = |certificate| async move {
                    let socket = TcpStream::connect(address).await.expect("connect REST");
                    connect_with_expected_leaf(socket, certificate).await
                };
                let mut established = BufReader::new(connect(original.cert.der().clone()).await);
                assert_eq!(health_status(&mut established).await, 200);
                files.install(&replacement);
                drop(connect(replacement.cert.der().clone()).await);

                std::fs::write(&files.key, original.signing_key.serialize_pem()).unwrap();
                drop(connect(replacement.cert.der().clone()).await);
                files.install(&original);
                drop(connect(original.cert.der().clone()).await);
                health_status(&mut established).await
            })
            .await
            .expect("TLS rotation connections finish");

            // Assert
            assert_eq!(status, 200);
            shutdown.request();
            tokio::time::timeout(Duration::from_secs(5), server)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        });
}

async fn health_status(stream: &mut BufReader<TlsStream<TcpStream>>) -> u16 {
    stream
        .get_mut()
        .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let mut line = String::new();
    stream.read_line(&mut line).await.unwrap();
    let status = line
        .split_ascii_whitespace()
        .nth(1)
        .expect("HTTP status")
        .parse()
        .unwrap();
    let mut length = None;
    loop {
        line.clear();
        assert!(
            stream.read_line(&mut line).await.unwrap() > 0,
            "complete HTTP headers"
        );
        if line == "\r\n" {
            break;
        }
        if let Some((_, value)) = line
            .split_once(':')
            .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        {
            length = Some(value.trim().parse::<usize>().expect("HTTP body length"));
        }
    }
    let length = length.expect("health response Content-Length");
    assert!(length <= 4096, "bounded health response fixture");
    stream.read_exact(&mut vec![0; length]).await.unwrap();
    status
}
