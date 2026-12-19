use std::future::{ready, Future};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, CassieRuntimeConfigError};
use cassie_runtime::CassieError;
use cassie_test_support::support_sql::install_vector_extension;
use cassie_test_support::support_temp_dirs::IsolatedDataDir;
use tokio::net::TcpListener;
use tokio_postgres::NoTls;

use super::tier6_bootstrap_config::resolve_config;
use super::tier6_indexed_fixture::Fixture;
use super::tier6_transport_fixture::{TransportFixture, MAX_RESULT_ROWS};
use super::workloads::{
    http_transport_document_create_get_delete, pgwire_transport_binary_query,
    pgwire_transport_connection_churn, pgwire_transport_extended_query, runtime, BenchContext,
};

fn run(test: impl Future<Output = ()>) {
    runtime().block_on(async {
        tokio::time::timeout(Duration::from_secs(20), test)
            .await
            .expect("finish the Tier 6 fixture test");
    });
}

async fn bound_listener() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    (listener, address)
}

async fn authenticate(address: SocketAddr, supplied: &CassieRuntimeConfig) -> String {
    let (client, driver) = tokio_postgres::Config::new()
        .host("127.0.0.1")
        .port(address.port())
        .user("root")
        .dbname(&supplied.database)
        .password(&supplied.password)
        .connect(NoTls)
        .await
        .expect("authenticate with the original fixture credential");
    let driver = tokio::spawn(driver);
    let row = client
        .query_one("SELECT marker FROM soak_auth_probe", &[])
        .await
        .unwrap();
    let marker = row.get::<_, String>(0);
    drop(client);
    driver.await.unwrap().unwrap();
    marker
}

#[test]
fn should_authenticate_the_unset_password_transport_fixture() {
    // Arrange
    let identity = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let incoming = CassieRuntimeConfig {
        rest_tls_cert_pem: Some(identity.cert.pem()),
        rest_tls_key_pem: Some(identity.signing_key.serialize_pem()),
        ..CassieRuntimeConfig::default()
    };
    assert_eq!(incoming.password.as_str(), "");
    let fixture = TransportFixture::prepare(incoming, |config| {
        let context =
            BenchContext::start(Cassie::new_in_memory_with_config(config)?, PathBuf::new())?;
        install_vector_extension(&context.cassie);
        let root = context.cassie.create_session("root", None);
        context.cassie.execute_sql(
            &root,
            "CREATE TABLE bench_documents (id TEXT, title TEXT, body TEXT, score INT, status TEXT, embedding VECTOR(3))",
            vec![],
        )?;
        let values = (1..=20)
            .map(|id| format!("('doc-{id}', 'title-1', 1)"))
            .collect::<Vec<_>>()
            .join(", ");
        context.cassie.execute_sql(
            &root,
            &format!("INSERT INTO bench_documents (id, title, score) VALUES {values}"),
            vec![],
        )?;
        Ok(context)
    })
    .unwrap();

    run(async {
        // Act
        let (pgwire, http) = fixture.start_listeners().await.unwrap();
        let pgwire_addr = pgwire.listener_address();
        let http_addr = http.listener_address();
        let extended = pgwire_transport_extended_query(&pgwire).await;
        let binary = pgwire_transport_binary_query(&pgwire).await;
        let churn = pgwire_transport_connection_churn(&pgwire).await;
        let http_operations = http_transport_document_create_get_delete(&http).await;
        http.shutdown().await.unwrap();
        pgwire.shutdown().await.unwrap();

        // Assert
        assert!(fixture.context.cassie.rest_tls_enabled());
        assert_eq!(
            fixture.context.cassie.runtime().limits().max_result_rows,
            MAX_RESULT_ROWS
        );
        assert_eq!((extended, binary, churn, http_operations), (20, 20, 20, 3));
        assert!(TcpStream::connect(pgwire_addr).is_err());
        assert!(TcpStream::connect(http_addr).is_err());
        fixture.context.cassie.shutdown();
    });
}

#[test]
fn should_preserve_the_indexed_fixture_credential_across_reopen() {
    // Arrange
    let directory = IsolatedDataDir::new("tier6-indexed-explicit-password");
    let path = directory.path().join("indexed");
    let supplied = CassieRuntimeConfig {
        password: uuid::Uuid::new_v4().to_string(),
        ..CassieRuntimeConfig::default()
    };
    let config = resolve_config(supplied.clone());

    run(async {
        let (listener, address) = bound_listener().await;
        let (fixture, writer) = Fixture::open(&path, &config, ready(Ok(listener)))
            .await
            .unwrap();
        writer
            .batch_execute("CREATE TABLE soak_auth_probe (marker TEXT)")
            .await
            .unwrap();
        writer
            .batch_execute("INSERT INTO soak_auth_probe VALUES ('retained')")
            .await
            .unwrap();

        // Act
        let primary = authenticate(address, &supplied).await;
        let right = fixture.connect().await;
        let first_reader = right
            .query_one("SELECT marker FROM soak_auth_probe", &[])
            .await
            .unwrap()
            .get::<_, String>(0);
        drop((writer, right));
        fixture.shutdown().await;
        let (listener, address) = bound_listener().await;
        let (reopened, reader) = Fixture::open(&path, &config, ready(Ok(listener)))
            .await
            .unwrap();
        let recovered = authenticate(address, &supplied).await;
        let marker = reader
            .query_one("SELECT marker FROM soak_auth_probe", &[])
            .await
            .unwrap()
            .get::<_, String>(0);
        drop(reader);
        reopened.shutdown().await;

        // Assert
        assert_eq!(
            (
                primary.as_str(),
                first_reader.as_str(),
                recovered.as_str(),
                marker.as_str()
            ),
            ("retained", "retained", "retained", "retained")
        );
    });
}

#[test]
fn should_return_the_indexed_fixture_startup_error_from_its_bound_listener() {
    // Arrange
    let directory = IsolatedDataDir::new("tier6-indexed-invalid-listener");
    let path = directory.path().join("indexed");
    let config = resolve_config(CassieRuntimeConfig::default());
    let mut invalid = config.clone();
    invalid.pgwire_tls_cert_pem = Some("deliberately unpaired".to_owned());

    run(async {
        let (listener, address) = bound_listener().await;

        // Act
        let error = Fixture::open(&path, &invalid, ready(Ok(listener)))
            .await
            .err()
            .expect("startup rejects a missing pgwire TLS key");
        let rebound = TcpListener::bind(address).await.unwrap();
        let (reopened, reader) = Fixture::open(&path, &config, ready(Ok(rebound)))
            .await
            .unwrap();
        let row = reader.query_one("SELECT 42", &[]).await.unwrap();
        drop(reader);
        let native = Arc::downgrade(&reopened.cassie.midge);
        reopened.shutdown().await;

        // Assert
        assert!(matches!(
            error,
            CassieError::Configuration(message)
                if message == CassieRuntimeConfigError::PgwireTlsPair.to_string()
        ));
        assert_eq!(row.get::<_, i32>(0), 42);
        assert!(
            native.upgrade().is_none(),
            "failed and reopened fixture owners retired"
        );
    });
}
