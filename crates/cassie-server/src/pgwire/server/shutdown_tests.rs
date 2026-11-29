use std::sync::Arc;
use std::time::Duration;

use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;
use crate::shutdown::Shutdown;

#[test]
fn should_exit_pgwire_listener_when_shutdown_was_requested_before_serving() {
    // Arrange
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let config = CassieRuntimeConfig {
                password: uuid::Uuid::new_v4().to_string(),
                ..CassieRuntimeConfig::default()
            };
            let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).unwrap());
            cassie.startup().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let shutdown = Arc::new(Shutdown::new());
            shutdown.request();

            // Act
            let outcome = tokio::time::timeout(
                Duration::from_secs(30),
                super::run_with_listener_and_shutdown(listener, cassie, config, shutdown),
            )
            .await;

            // Assert
            assert!(
                outcome.is_ok(),
                "listener missed the earlier shutdown request"
            );
            assert!(outcome.unwrap().is_ok());
        });
}
