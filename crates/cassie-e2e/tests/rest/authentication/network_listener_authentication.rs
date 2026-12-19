use std::sync::Arc;
use std::time::Duration;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use uuid::Uuid;

use super::support_pgwire as pgwire;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

fn password_config(password: String) -> CassieRuntimeConfig {
    CassieRuntimeConfig {
        password,
        ..CassieRuntimeConfig::default()
    }
}

async fn listener_startup_error(
    address: &str,
    cassie: Cassie,
    config: CassieRuntimeConfig,
) -> cassie_runtime::CassieError {
    tokio::time::timeout(
        Duration::from_secs(2),
        cassie::pgwire::server::run(address.to_string(), Arc::new(cassie), config),
    )
    .await
    .expect("listener validation should complete")
    .expect_err("unsafe listener must fail startup")
}

async fn failed_pgwire_auth_payload(address: std::net::SocketAddr) -> Vec<u8> {
    let socket = tokio::net::TcpStream::connect(address)
        .await
        .expect("connect pgwire");
    let (mut reader, mut writer) = tokio::io::split(socket);
    tokio::io::AsyncWriteExt::write_all(&mut writer, &pgwire::startup_frame("root", "postgres"))
        .await
        .expect("write startup");
    tokio::io::AsyncWriteExt::flush(&mut writer)
        .await
        .expect("flush startup");
    let authentication = pgwire::read_wire_frame(&mut reader).await;
    assert_eq!(authentication.0, b'R');
    let wrong_password = Uuid::new_v4().to_string();
    tokio::io::AsyncWriteExt::write_all(&mut writer, &pgwire::password_message(&wrong_password))
        .await
        .expect("write password");
    tokio::io::AsyncWriteExt::flush(&mut writer)
        .await
        .expect("flush password");
    let error = pgwire::read_wire_frame(&mut reader).await;
    assert_eq!(error.0, b'E');
    error.1
}

#[test]
fn should_allow_passwordless_bootstrap_for_embedded_use_without_listeners() {
    // Arrange
    let path = pgwire::data_dir("embedded-passwordless");
    let config = password_config(String::new());
    let cassie = Cassie::new_in_memory_with_config(config).expect("cassie");
    cassie.startup().expect("startup");

    // Act
    let session = cassie.authenticate_role("root", None, None);

    // Assert
    assert!(session.is_ok());
    drop(cassie);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_reject_passwordless_pgwire_listener_at_actual_loopback_address() {
    // Arrange
    let path = pgwire::data_dir("listener-passwordless");
    let config = password_config(String::new());
    let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("cassie");
    cassie.startup().expect("startup");

    runtime().block_on(async {
        // Act
        let error = listener_startup_error("localhost:0", cassie, config).await;

        // Assert
        assert!(error.to_string().contains("bootstrap password is empty"));
        assert!(error.to_string().contains("network listener"));
    });

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_reject_passwordless_rest_listener_at_actual_loopback_address() {
    // Arrange
    let path = pgwire::data_dir("rest-listener-passwordless");
    let config = password_config(String::new());
    let cassie = Cassie::new_in_memory_with_config(config).expect("cassie");
    cassie.startup().expect("startup");

    runtime().block_on(async {
        // Act
        let error = tokio::time::timeout(
            Duration::from_secs(2),
            cassie::rest::router::run("127.0.0.1:0".to_string(), cassie),
        )
        .await
        .expect("listener validation should complete")
        .expect_err("passwordless REST listener must fail startup");

        // Assert
        assert!(error.to_string().contains("bootstrap password is empty"));
        assert!(error.to_string().contains("network listener"));
    });

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_rotate_persisted_passwordless_role_before_pgwire_listener_startup() {
    // Arrange
    pgwire::use_local_storage();
    let path = pgwire::data_dir("persisted-passwordless");
    {
        let cassie = Cassie::new_with_data_dir_and_config(&path, password_config(String::new()))
            .expect("passwordless cassie");
        cassie.startup().expect("passwordless startup");
        cassie.shutdown();
    }
    let password = Uuid::new_v4().to_string();
    let config = password_config(password.clone());
    let cassie = Cassie::new_with_data_dir_and_config(&path, config.clone()).expect("cassie");
    cassie.startup().expect("startup");

    runtime().block_on(async {
        // Act
        let authenticated = cassie.authenticate_role("root", Some(&password), None);

        // Assert
        assert!(authenticated.is_ok());
        let shutdown = Arc::new(cassie::shutdown::Shutdown::new());
        let shutdown_signal = shutdown.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            shutdown_signal.request();
        });
        cassie::pgwire::server::run_with_shutdown(
            "127.0.0.1:0".to_string(),
            Arc::new(cassie),
            config,
            shutdown,
        )
        .await
        .expect("rotated credentials permit pgwire listener");
    });

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_rotate_persisted_passwordless_role_before_rest_listener_startup() {
    // Arrange
    pgwire::use_local_storage();
    let path = pgwire::data_dir("rest-persisted-passwordless");
    {
        let cassie = Cassie::new_with_data_dir_and_config(&path, password_config(String::new()))
            .expect("passwordless cassie");
        cassie.startup().expect("passwordless startup");
        cassie.shutdown();
    }
    let password = Uuid::new_v4().to_string();
    let config = password_config(password.clone());
    let cassie = Cassie::new_with_data_dir_and_config(&path, config).expect("cassie");
    cassie.startup().expect("startup");

    runtime().block_on(async {
        // Act
        let authenticated = cassie.authenticate_role("root", Some(&password), None);

        // Assert
        assert!(authenticated.is_ok());
        let shutdown = Arc::new(cassie::shutdown::Shutdown::new());
        let shutdown_signal = shutdown.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            shutdown_signal.request();
        });
        cassie::rest::router::run_with_shutdown("127.0.0.1:0".to_string(), cassie, shutdown)
            .await
            .expect("rotated credentials permit REST listener");
    });

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_reject_unconfigured_root_password_for_network_listener() {
    // Arrange
    let path = pgwire::data_dir("default-password-non-loopback");
    let config = CassieRuntimeConfig::default();
    let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("cassie");
    cassie.startup().expect("startup");

    runtime().block_on(async {
        // Act
        let error = listener_startup_error("0.0.0.0:0", cassie, config).await;

        // Assert
        assert!(error.to_string().contains("bootstrap password is empty"));
        assert!(error.to_string().contains("0.0.0.0:0"));
    });

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_require_tls_for_actual_non_loopback_pgwire_listener() {
    // Arrange
    let path = pgwire::data_dir("non-loopback-tls");
    let config = password_config(Uuid::new_v4().to_string());
    let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("cassie");
    cassie.startup().expect("startup");

    runtime().block_on(async {
        // Act
        let error = listener_startup_error("0.0.0.0:0", cassie, config).await;

        // Assert
        assert!(error.to_string().contains("pgwire TLS is required"));
        assert!(error.to_string().contains("0.0.0.0:0"));
    });

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_allow_an_actual_http_rest_listener_with_external_https() {
    // Arrange
    let config = CassieRuntimeConfig {
        rest_external_https: true,
        ..password_config(Uuid::new_v4().to_string())
    };
    let cassie = Cassie::new_in_memory_with_config(config).expect("cassie");
    cassie.startup().expect("startup");

    runtime().block_on(async {
        let listener = tokio::net::TcpListener::bind("0.0.0.0:0")
            .await
            .expect("bind private HTTP target");
        let port = listener.local_addr().expect("listener address").port();
        let shutdown = Arc::new(cassie::shutdown::Shutdown::new());
        let server = tokio::spawn(cassie::rest::router::run_with_listener_and_shutdown(
            listener,
            cassie,
            Arc::clone(&shutdown),
        ));
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .expect("HTTP client");

        // Act
        let result = client
            .get(format!("http://127.0.0.1:{port}/health"))
            .send()
            .await;
        shutdown.request();
        let shutdown_result = tokio::time::timeout(Duration::from_secs(2), server).await;

        // Assert
        let response = result.expect("REST target HTTP response");
        assert_eq!(response.status(), 200);
        assert!(response.headers().contains_key("strict-transport-security"));
        shutdown_result
            .expect("shutdown deadline")
            .expect("REST task")
            .expect("REST server accepted listener");
    });
}

#[test]
fn should_reject_an_actual_non_loopback_pgwire_listener_with_external_rest_https() {
    // Arrange
    let config = CassieRuntimeConfig {
        rest_external_https: true,
        ..password_config(Uuid::new_v4().to_string())
    };
    let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("cassie");
    cassie.startup().expect("startup");

    runtime().block_on(async {
        // Act
        let error = listener_startup_error("0.0.0.0:0", cassie, config).await;

        // Assert
        assert!(error.to_string().contains("pgwire TLS is required"));
    });
}

#[test]
fn should_authenticate_non_empty_password_on_loopback_pgwire_listener() {
    // Arrange
    let path = pgwire::data_dir("loopback-authenticated");
    let password = Uuid::new_v4().to_string();
    let config = password_config(password.clone());
    let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("cassie");
    cassie.startup().expect("startup");

    runtime().block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("reserve listener");
        let address = listener.local_addr().expect("listener address");
        let server = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
            listener,
            Arc::new(cassie),
            config,
            Arc::new(cassie::shutdown::Shutdown::new()),
        ));
        let socket = tokio::net::TcpStream::connect(address)
            .await
            .expect("connect pgwire");
        let (mut reader, mut writer) = tokio::io::split(socket);

        // Act
        pgwire::complete_startup_with_password(&mut reader, &mut writer, &password).await;

        // Assert
        assert!(!server.is_finished());
        server.abort();
        let _ = server.await;
    });

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_distinguish_pgwire_throttling_from_invalid_credentials() {
    // Arrange
    let path = pgwire::data_dir("pgwire-auth-throttle");
    let config = CassieRuntimeConfig {
        password: crate::support_sql::test_root_password().to_owned(),
        auth_user_attempts_per_minute: 1,
        auth_ip_attempts_per_minute: 10,
        ..CassieRuntimeConfig::default()
    };
    let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("cassie");
    cassie.startup().expect("startup");

    runtime().block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("reserve listener");
        let address = listener.local_addr().expect("listener address");
        let server = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
            listener,
            Arc::new(cassie),
            config,
            Arc::new(cassie::shutdown::Shutdown::new()),
        ));

        // Act
        let invalid = failed_pgwire_auth_payload(address).await;
        let throttled = failed_pgwire_auth_payload(address).await;

        // Assert
        assert!(pgwire::parse_error_fields(&invalid)
            .iter()
            .any(|(key, value)| *key == 'C' && value == "28P01"));
        assert!(pgwire::parse_error_fields(&throttled)
            .iter()
            .any(|(key, value)| *key == 'C' && value == "53300"));
        assert!(String::from_utf8_lossy(&throttled).contains("authentication rate limit exceeded"));
        server.abort();
        let _ = server.await;
    });

    let _ = std::fs::remove_dir_all(path);
}
