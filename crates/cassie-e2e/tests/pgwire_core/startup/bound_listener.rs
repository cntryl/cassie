//! Listener ownership and transport validation without startup timing assumptions.

use std::sync::Arc;
use std::time::Duration;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;

use crate::support_pgwire as wire;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime")
}

fn authenticated_config() -> CassieRuntimeConfig {
    CassieRuntimeConfig {
        password: crate::support_sql::test_root_password().to_owned(),
        ..CassieRuntimeConfig::default()
    }
}

#[test]
fn should_serve_authenticated_queries_given_an_owned_listener_when_clients_connect_immediately() {
    // Arrange
    let path = wire::data_dir("bound-listener-startup");
    let config = authenticated_config();
    let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).expect("Cassie"));
    cassie.startup().expect("startup");
    runtime().block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let address = listener.local_addr().expect("listener address");
        let shutdown = Arc::new(cassie::shutdown::Shutdown::new());

        // Act
        let server = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
            listener,
            cassie,
            config,
            Arc::clone(&shutdown),
        ));
        let socket = tokio::net::TcpStream::connect(address)
            .await
            .expect("connect without a startup wait");
        let (mut reader, mut writer) = socket.into_split();
        wire::complete_startup(&mut reader, &mut writer).await;
        wire::write_frames(&mut writer, vec![wire::simple_query_frame("SELECT 7")]).await;
        let frames =
            wire::read_frames_until_ready_within(&mut reader, Duration::from_secs(5)).await;
        shutdown.request();
        let stopped = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("shutdown completes")
            .expect("server task");

        // Assert
        assert_eq!(wire::error_code(&frames), None);
        assert_eq!(wire::data_rows(&frames), vec![vec![Some("7".to_owned())]]);
        assert_eq!(
            frames.last().map(|frame| frame.1.as_slice()),
            Some(&b"I"[..])
        );
        stopped.expect("graceful server shutdown");
    });
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_reject_insecure_transport_given_a_wildcard_listener_when_serving_is_requested() {
    // Arrange
    let path = wire::data_dir("bound-listener-transport");
    let config = CassieRuntimeConfig {
        password: "bound-listener-test-password".to_owned(),
        ..CassieRuntimeConfig::default()
    };
    let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).expect("Cassie"));
    let error = runtime().block_on(async {
        let listener = tokio::net::TcpListener::bind("0.0.0.0:0")
            .await
            .expect("bind wildcard listener");

        // Act
        cassie::pgwire::server::run_with_listener(listener, cassie, config)
            .await
            .expect_err("actual listener requires TLS")
    });

    // Assert
    assert!(error.to_string().contains("TLS"), "{error}");
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_reject_invalid_tls_identity_given_an_owned_listener_when_serving_is_requested() {
    // Arrange
    let path = wire::data_dir("bound-listener-invalid-tls");
    let mut config = authenticated_config();
    config.pgwire_tls_cert_file = Some(format!("{path}/missing-cert.pem"));
    config.pgwire_tls_key_file = Some(format!("{path}/missing-key.pem"));
    let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).expect("Cassie"));
    let error = runtime().block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");

        // Act
        cassie::pgwire::server::run_with_listener(listener, cassie, config)
            .await
            .expect_err("invalid identity cannot serve clients")
    });

    // Assert
    assert!(
        error.to_string().contains("pgwire TLS certificate"),
        "{error}"
    );
    let _ = std::fs::remove_dir_all(path);
}

async fn fresh_login(address: std::net::SocketAddr, password: &str) -> Result<(), String> {
    let mut config = tokio_postgres::Config::new();
    config
        .host("127.0.0.1")
        .port(address.port())
        .user("reader")
        .password(password)
        .dbname("postgres")
        .ssl_mode(tokio_postgres::config::SslMode::Disable);
    match config.connect(tokio_postgres::NoTls).await {
        Ok(_) => Ok(()),
        Err(error) => {
            let rejection = error.as_db_error().expect("pgwire authentication response");
            assert_eq!(rejection.severity(), "FATAL");
            assert!(!rejection.message().contains(password));
            Err(rejection.code().code().to_owned())
        }
    }
}

/// Refs #2072.
#[test]
fn should_recheck_login_authority_on_every_new_pgwire_connection() {
    // Arrange
    let config = authenticated_config();
    let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).unwrap());
    cassie.startup().unwrap();
    let original = uuid::Uuid::new_v4().to_string();
    let rotated = uuid::Uuid::new_v4().to_string();
    let replacement = uuid::Uuid::new_v4().to_string();
    cassie
        .create_role("reader", true, Some(original.clone()), false)
        .unwrap();
    runtime().block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = Arc::new(cassie::shutdown::Shutdown::new());
        let server = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
            listener,
            Arc::clone(&cassie),
            config,
            Arc::clone(&shutdown),
        ));

        // Act
        let outcomes = tokio::time::timeout(Duration::from_secs(30), async {
            let first = fresh_login(address, &original).await;
            let repeated = fresh_login(address, &original).await;
            cassie
                .alter_role("reader", None, Some(rotated.clone()))
                .unwrap();
            let old = fresh_login(address, &original).await;
            let current = fresh_login(address, &rotated).await;
            cassie.alter_role("reader", Some(false), None).unwrap();
            let revoked = fresh_login(address, &rotated).await;
            cassie.drop_role("reader", false).unwrap();
            let dropped = fresh_login(address, &rotated).await;
            cassie
                .create_role("reader", true, Some(replacement.clone()), false)
                .unwrap();
            let stale = fresh_login(address, &rotated).await;
            let recreated = fresh_login(address, &replacement).await;
            [
                first, repeated, old, current, revoked, dropped, stale, recreated,
            ]
        })
        .await
        .expect("login lifecycle");
        shutdown.request();
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("shutdown")
            .expect("server task")
            .expect("graceful stop");

        // Assert
        let denied = || Err("28P01".to_owned());
        assert_eq!(
            outcomes,
            [
                Ok(()),
                Ok(()),
                denied(),
                Ok(()),
                denied(),
                denied(),
                denied(),
                Ok(())
            ]
        );
        let pgwire = cassie.runtime().snapshot().pgwire;
        assert_eq!(pgwire.auth_ok_total, 4);
        assert_eq!(pgwire.auth_failed_total, 4);
        assert_eq!(pgwire.active_password_auth_workers, 0);
        assert_eq!(pgwire.active_sessions, 0);
    });
}
