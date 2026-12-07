use std::sync::Arc;
use std::time::Duration;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie_test_support::support_sql::with_test_root_password;
use tokio::net::{TcpListener, TcpStream};

use super::pgwire_listener::PgwireListener;
use super::workloads::PgwireTransportBenchContext;

fn fixture() -> (Arc<Cassie>, CassieRuntimeConfig) {
    let config = with_test_root_password(CassieRuntimeConfig::default());
    let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("create memory fixture");
    cassie.startup().expect("start memory fixture");
    (Arc::new(cassie), config)
}

#[test]
fn should_release_owned_pgwire_listeners_after_concurrent_startup() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (first, first_config) = fixture();
        let (second, second_config) = fixture();
        let first_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let second_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first_addr = first_listener.local_addr().unwrap();
        let second_addr = second_listener.local_addr().unwrap();

        // Act
        let (
            (mut first_server, first_client, first_driver),
            (mut second_server, second_client, second_driver),
        ) = tokio::try_join!(
            PgwireListener::start(first_listener, first, &first_config),
            PgwireListener::start(second_listener, second, &second_config),
        )
        .expect("start both owned servers");
        let first_row = first_client.query_one("SELECT 11::INT", &[]).await.unwrap();
        let second_row = second_client
            .query_one("SELECT 22::INT", &[])
            .await
            .unwrap();
        drop(first_client);
        drop(second_client);
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::try_join!(first_driver, second_driver)
        })
        .await
        .expect("both clients close before the deadline")
        .expect("join both client drivers");
        tokio::try_join!(first_server.shutdown(), second_server.shutdown())
            .expect("join both stopping servers");

        // Assert
        assert_eq!(first_server.port(), first_addr.port());
        assert_eq!(second_server.port(), second_addr.port());
        assert_ne!(first_addr, second_addr);
        assert_eq!(first_row.get::<_, i32>(0), 11);
        assert_eq!(second_row.get::<_, i32>(0), 22);
        assert!(TcpStream::connect(first_addr).await.is_err());
        assert!(TcpStream::connect(second_addr).await.is_err());
    });
}

#[test]
fn should_release_the_pgwire_socket_after_an_early_server_error() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (cassie, mut config) = fixture();
        config.limits.pgwire_max_connections = usize::MAX;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        // Act
        let error = PgwireListener::start(listener, cassie, &config)
            .await
            .err()
            .expect("startup should fail");

        // Assert
        assert!(
            error.to_string().contains("CASSIE_PGWIRE_MAX_CONNECTIONS"),
            "server configuration cause was lost: {error}"
        );
        assert!(TcpStream::connect(addr).await.is_err());
    });
}

#[test]
fn should_release_owned_pgwire_socket_when_post_handshake_setup_fails() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (cassie, config) = fixture();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();

        // Act
        let error =
            PgwireListener::start_with_setup(listener, cassie, &config, async |client, _port| {
                client
                    .prepare("SELECT id FROM missing_pgwire_benchmark_rows")
                    .await
                    .map_err(|error| cassie::app::CassieError::Execution(format!("{error:?}")))
            })
            .await
            .err()
            .expect("setup should fail after the client handshake");

        // Assert
        assert!(error.to_string().contains("missing_pgwire_benchmark_rows"));
        // The synchronous bind keeps the current-thread server from polling an
        // unjoined cancellation between failure and the socket assertion.
        let replacement = tokio::net::TcpSocket::new_v4().expect("create replacement socket");
        replacement
            .set_reuseaddr(true)
            .expect("reuse closed connection address");
        replacement
            .bind(address)
            .expect("bind immediately after failed setup");
    });
}

#[test]
fn should_release_owned_pgwire_socket_when_the_driver_is_cancelled() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (cassie, config) = fixture();
        cassie
            .execute_sql(
                &cassie.create_session("root", None),
                "CREATE TABLE bench_documents (id INT, title TEXT, score INT)",
                vec![],
            )
            .expect("create the transport fixture schema");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let context =
            PgwireTransportBenchContext::start_with_cancelled_driver(listener, cassie, &config)
                .await
                .expect("start the fixture and cancel its driver");

        // Act
        let error = context
            .shutdown()
            .await
            .expect_err("shutdown should report the driver cancellation");

        // Assert
        assert!(
            error.to_string().contains("was cancelled"),
            "shutdown should retain the PostgreSQL driver error: {error}"
        );
        // A synchronous bind cannot let a detached listener task poll on
        // this runtime between the shutdown result and the assertion.
        let replacement = tokio::net::TcpSocket::new_v4().expect("create replacement socket");
        replacement
            .set_reuseaddr(true)
            .expect("reuse closed connection address");
        replacement
            .bind(address)
            .expect("bind immediately after shutdown with a cancelled driver");
    });
}
