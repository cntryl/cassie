use std::sync::Arc;
use std::time::Duration;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie_test_support::support_sql::with_test_root_password;
use tokio::net::{TcpListener, TcpStream};

use super::pgwire_listener::PgwireListener;

fn fixture() -> (Arc<Cassie>, CassieRuntimeConfig) {
    let config = with_test_root_password(CassieRuntimeConfig::default());
    let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("create memory fixture");
    cassie.startup().expect("start memory fixture");
    (Arc::new(cassie), config)
}

#[test]
fn should_start_owned_pgwire_listeners_concurrently_and_close_both_ports() {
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
fn should_report_an_early_pgwire_server_error_and_release_its_listener() {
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
