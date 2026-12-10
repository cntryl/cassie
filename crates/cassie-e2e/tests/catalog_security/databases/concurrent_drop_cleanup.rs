//! Concurrent pgwire DROP DATABASE through the foreground deferred cleanup boundary.

use std::sync::{mpsc, Arc};
use std::time::Duration;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;

const GUARD: Duration = Duration::from_secs(5);

#[test]
fn should_finish_concurrent_database_drops_after_a_captured_cleanup_owner_retires() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::timeout(GUARD * 3, async {
                // Arrange
                let config = CassieRuntimeConfig {
                    password: crate::support_sql::test_root_password().to_owned(),
                    ..CassieRuntimeConfig::default()
                };
                let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).unwrap());
                cassie.startup().unwrap();
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let mut driver = tokio_postgres::Config::new();
                driver
                    .host("127.0.0.1")
                    .port(listener.local_addr().unwrap().port())
                    .user("root")
                    .password(&config.password)
                    .dbname("postgres");
                let shutdown = Arc::new(cassie::shutdown::Shutdown::new());
                let server = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
                    listener,
                    Arc::clone(&cassie),
                    config,
                    Arc::clone(&shutdown),
                ));
                let (first, first_driver) = driver.connect(tokio_postgres::NoTls).await.unwrap();
                let (second, second_driver) = driver.connect(tokio_postgres::NoTls).await.unwrap();
                let first_driver = tokio::spawn(first_driver);
                let second_driver = tokio::spawn(second_driver);
                for name in ["cleanup_a", "cleanup_b"] {
                    first
                        .batch_execute(&format!("CREATE DATABASE {name}"))
                        .await
                        .unwrap();
                }
                let a = cassie.midge.get_database("cleanup_a").unwrap().unwrap();
                let b = cassie.midge.get_database("cleanup_b").unwrap().unwrap();
                let (entered, captured) = tokio::sync::oneshot::channel();
                let (release, resumed) = mpsc::channel();
                let _pause = cassie
                    .midge
                    .observe_next_live_schema_cleanup_capture_for_test(
                        Some("cleanup_a"),
                        move || {
                            entered.send(()).unwrap();
                            resumed.recv_timeout(GUARD).unwrap();
                        },
                    );

                // Act
                let first_drop =
                    tokio::spawn(
                        async move { first.batch_execute("DROP DATABASE cleanup_a").await },
                    );
                tokio::time::timeout(GUARD, captured)
                    .await
                    .unwrap()
                    .unwrap();
                let a_was_absent = cassie.midge.get_database("cleanup_a").unwrap().is_none();
                let b_was_present =
                    cassie.midge.get_database("cleanup_b").unwrap() == Some(b.clone());
                let second_drop = second.batch_execute("DROP DATABASE cleanup_b").await;
                release.send(()).unwrap();
                let first_result = first_drop.await.unwrap();
                let remaining = cassie.midge.physical_family_names_for_test().unwrap();
                let missing_target = second.batch_execute("DROP DATABASE cleanup_a").await;

                // Assert
                assert!(a_was_absent && b_was_present);
                first_result.expect("first DROP must not report a retired peer");
                second_drop.expect("second DROP must retire its own owner");
                let missing = missing_target.unwrap_err();
                let missing = missing.as_db_error().unwrap();
                assert_eq!(
                    missing.code(),
                    &tokio_postgres::error::SqlState::INVALID_CATALOG_NAME
                );
                assert!(missing.message().contains("cleanup_a"));
                for owner in [a, b] {
                    assert!(cassie.midge.get_database(&owner.name).unwrap().is_none());
                    assert!(!remaining.contains(&owner.physical_family));
                }

                drop(second);
                first_driver.await.unwrap().unwrap();
                second_driver.await.unwrap().unwrap();
                shutdown.request();
                server.await.unwrap().unwrap();
            })
            .await
            .expect("concurrent database drop fixture");
        });
}
