use std::sync::Arc;
use std::time::Duration;

use cassie::app::{Cassie, CassieSession, SessionTransactionStatus};
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;
use cassie_runtime::CassieError;
use cassie_test_support::support_sql::with_test_root_password;
use tokio::net::{TcpListener, TcpStream};

use super::workloads::{
    pgwire_listener::PgwireListener, prepare_pgwire_client_pool, PgwireTransportBenchContext,
};

#[path = "../../../benches/tier5_product_projection/writer.rs"]
mod projection_writer;

fn fixture() -> (Arc<Cassie>, CassieRuntimeConfig) {
    let config = with_test_root_password(CassieRuntimeConfig::default());
    let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("create memory fixture");
    cassie.startup().expect("start memory fixture");
    (Arc::new(cassie), config)
}

fn product_projection_fixture() -> (Arc<Cassie>, CassieSession, CassieSession) {
    let (cassie, _) = fixture();
    let reader = cassie.create_session("root", None);
    let writer = cassie.create_session("product-projector", None);
    for sql in [
        "CREATE TABLE product_projection_rows (id INT PRIMARY KEY, email TEXT NOT NULL)",
        "INSERT INTO product_projection_rows VALUES (1, 'row-1-seed')",
        "CREATE TABLE product_projection_checkpoint (position BIGINT NOT NULL CHECK (position >= 0))",
        "INSERT INTO product_projection_checkpoint VALUES (0)",
    ] {
        cassie
            .execute_sql(&reader, sql, Vec::new())
            .expect("seed one product projection row and checkpoint");
    }
    (cassie, reader, writer)
}

fn product_projection_rows(cassie: &Cassie, reader: &CassieSession) -> Vec<Vec<Value>> {
    let sql = "SELECT p.email, c.position FROM product_projection_rows p \
               CROSS JOIN product_projection_checkpoint c WHERE p.id = 1";
    cassie
        .execute_sql(reader, sql, Vec::new())
        .expect("read the projection and checkpoint from another session")
        .rows()
        .to_vec()
}

/// Refs #1350.
#[test]
fn should_publish_the_product_row_and_checkpoint_before_acknowledgement() {
    // Arrange
    let (cassie, reader, writer) = product_projection_fixture();

    // Act
    let acknowledged = projection_writer::apply(&cassie, &writer, 1, 1);
    let visible = product_projection_rows(&cassie, &reader);

    // Assert
    acknowledged.expect("acknowledge a committed projection event");
    assert_eq!(
        visible,
        vec![vec![
            Value::String("row-1-version-1".to_owned()),
            Value::Int64(1)
        ]]
    );
}

/// Refs #1350.
#[test]
fn should_roll_back_the_product_transaction_given_a_checkpoint_error() {
    // Arrange
    let (cassie, reader, writer) = product_projection_fixture();

    // Act
    let failure = projection_writer::apply(&cassie, &writer, 1, -1)
        .expect_err("reject the invalid checkpoint");
    let visible = product_projection_rows(&cassie, &reader);

    // Assert
    assert_eq!(
        (
            failure.sql_state(),
            writer.transaction_status_snapshot(),
            visible
        ),
        (
            "23514",
            SessionTransactionStatus::Idle,
            vec![vec![
                Value::String("row-1-seed".to_owned()),
                Value::Int64(0)
            ]]
        ),
    );
}

pub(super) fn pool_client_config(
    port: u16,
    config: &CassieRuntimeConfig,
) -> tokio_postgres::Config {
    let mut client = tokio_postgres::Config::new();
    client
        .host("127.0.0.1")
        .port(port)
        .user("root")
        .password(config.password.as_str())
        .dbname(&config.database);
    client
}

pub(super) async fn tracked_pool_connection(
    config: &tokio_postgres::Config,
    drivers: &mut Vec<tokio::task::AbortHandle>,
) -> (tokio_postgres::Client, tokio::task::JoinHandle<()>) {
    let (client, connection) = config
        .connect(tokio_postgres::NoTls)
        .await
        .expect("connect the pool client");
    let connection = tokio::spawn(async move {
        connection.await.expect("pool client driver");
    });
    drivers.push(connection.abort_handle());
    (client, connection)
}

#[test]
fn should_join_prepared_pool_drivers_when_a_later_connection_fails() {
    // Arrange
    let runtime = super::workloads::runtime();
    runtime.block_on(async {
        let (cassie, config) = fixture();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (mut server, client, driver) = PgwireListener::start(listener, cassie, &config)
            .await
            .expect("start the PostgreSQL listener");
        let client_config = pool_client_config(server.port(), &config);
        let mut drivers = Vec::new();

        // Act
        let error = prepare_pgwire_client_pool(2, "SELECT 1", async || {
            if drivers.is_empty() {
                Ok(tracked_pool_connection(&client_config, &mut drivers).await)
            } else {
                Err(CassieError::Execution(
                    "injected pool connection failure".to_owned(),
                ))
            }
        })
        .await
        .err()
        .expect("fail after preparing the first client");

        // Assert
        assert!(matches!(
            error,
            CassieError::Execution(message) if message == "injected pool connection failure"
        ));
        assert_eq!(drivers.len(), 1);
        assert!(
            drivers[0].is_finished(),
            "the previously prepared driver was detached"
        );
        drop(client);
        driver.await.expect("join the initial client");
        server
            .shutdown()
            .await
            .expect("join the PostgreSQL listener");
    });
}

#[test]
fn should_join_the_current_pool_driver_when_preparation_fails() {
    // Arrange
    let runtime = super::workloads::runtime();
    runtime.block_on(async {
        let (cassie, config) = fixture();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (mut server, client, driver) = PgwireListener::start(listener, cassie, &config)
            .await
            .expect("start the PostgreSQL listener");
        let client_config = pool_client_config(server.port(), &config);
        let mut drivers = Vec::new();

        // Act
        let error = prepare_pgwire_client_pool(1, "SELECT id FROM missing_pool_rows", async || {
            Ok(tracked_pool_connection(&client_config, &mut drivers).await)
        })
        .await
        .err()
        .expect("fail preparation after the client connected");

        // Assert
        assert!(matches!(error, CassieError::Execution(_)));
        assert_eq!(drivers.len(), 1);
        assert!(
            drivers[0].is_finished(),
            "the just-connected driver was detached"
        );
        drop(client);
        driver.await.expect("join the initial client");
        server
            .shutdown()
            .await
            .expect("join the PostgreSQL listener");
    });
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
                    .map_err(|error| cassie_runtime::CassieError::Execution(format!("{error:?}")))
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

#[path = "../../../benches/tier5_connection_storm/login_samples.rs"]
mod login_samples;

#[path = "../../../benches/tier5_connection_storm/login_quota.rs"]
mod login_quota;

/// Refs #2072.
#[test]
fn should_require_the_hosted_password_profile_resource_limits() {
    // Arrange
    let cases = [
        ("100000 100000\n", "2147483648\n", "0\n", true),
        ("25000 25000", "2147483648", "0", true),
        ("max 100000", "2147483648", "0", false),
        ("200000 100000", "2147483648", "0", false),
        ("0 0", "2147483648", "0", false),
        ("100000 100000 extra", "2147483648", "0", false),
        ("100000 100000", "max", "0", false),
        ("100000 100000", "2147483648", "max", false),
    ];

    // Act
    let accepted = cases.map(|(cpu, ram, swap, _)| login_quota::is_hosted_quota(cpu, ram, swap));

    // Assert
    assert_eq!(accepted, cases.map(|(_, _, _, accepted)| accepted));
}

/// Refs #2072.
#[test]
fn should_count_each_password_sample_once_when_frames_overlap_or_are_missing() {
    use login_samples::{LoginSamples, Sample};

    // Arrange
    let fixtures = [
        (
            vec![
                "argon2::fill_memory",
                "cassie_engine::app::auth::verify_password",
            ],
            3,
        ),
        (
            vec!["<argon2::Argon2 as password_hash::PasswordVerifier>::verify_password"],
            4,
        ),
        (vec!["cassie_engine::app::auth::verify_password"], 5),
        (vec!["cassie_engine::app::auth::hash_password"], 1),
        (vec!["tokio_postgres::connect"], 2),
        (vec!["Unknown", "tokio::runtime::poll"], 6),
        (vec![], 7),
    ];
    let mut counts = LoginSamples::default();

    // Act
    let categories = fixtures.map(|(stack, count)| {
        let category = Sample::classify(stack.into_iter());
        counts.record(category, count);
        category
    });

    // Assert
    assert_eq!(
        categories,
        [
            Sample::Verification,
            Sample::Verification,
            Sample::Verification,
            Sample::Other,
            Sample::Other,
            Sample::Unresolved,
            Sample::Unresolved,
        ]
    );
    assert_eq!(counts.verification, 12);
    assert_eq!(counts.other, 3);
    assert_eq!(counts.unresolved, 13);
    assert_eq!(counts.total(), 28);
}

/// Refs #1350
#[test]
fn should_start_product_pgwire_from_the_default_password() {
    use crate::product_mixed::PgwireFixture;

    // Arrange
    let runtime = super::workloads::runtime();
    let incoming = CassieRuntimeConfig::default();
    assert_eq!(incoming.password, "");
    let config = super::workloads::resolve_tier4_fixture_config(incoming);
    let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("create product fixture");
    cassie.startup().expect("start product fixture");

    runtime.block_on(async {
        // Act
        let fixture = PgwireFixture::start(Arc::new(cassie), &config)
            .await
            .expect("authenticate product fixture");
        let mut readers = fixture.prepared_clients("SELECT 1::INT", 1).await;
        let (reader, driver, statement) = readers.pop().expect("prepared reader");
        let answer = reader
            .query_one(&statement, &[])
            .await
            .expect("read fixture");

        // Assert
        assert_eq!(answer.get::<_, i32>(0), 1);
        drop(reader);
        driver.await.expect("join product reader");
        fixture.shutdown().await;
    });
}
