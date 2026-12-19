use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;

use cassie::app::Cassie;
use cassie::config::{
    CassieRuntimeConfig, EmbeddingsRuntimeConfig, ExecutionResultCacheEnabled, LocalRuntimeConfig,
};
use cassie_runtime::CassieError;
use cassie_test_support::support_sql::with_test_root_password;
use cassie_test_support::support_temp_dirs::IsolatedDataDir;
use tokio::net::TcpListener;
use tokio::runtime::Runtime;

use super::pgwire::{pool_client_config, tracked_pool_connection};
use super::transport_fixture::{TransportFixture, TransportListeners};
use super::workloads::{
    http_transport_for_listener, http_transport_query, pgwire_transport_binary_query,
    pgwire_transport_concurrent_connections, pgwire_transport_connection_churn,
    pgwire_transport_extended_query, pgwire_transport_simple_query, prepare_pgwire_client_pool,
    runtime, BenchContext, PgwireTransportBenchContext, PGWIRE_SIMPLE_QUERY,
};

fn config() -> CassieRuntimeConfig {
    with_test_root_password(config_without_password())
}

fn config_without_password() -> CassieRuntimeConfig {
    let mut config = CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    config
}

fn disk_context(
    path: PathBuf,
    config: &CassieRuntimeConfig,
    observe_open: impl FnOnce(&Cassie),
) -> Result<BenchContext, CassieError> {
    let cassie = Cassie::new_local_with_data_dir_and_config(&path, config.clone())?;
    observe_open(&cassie);
    let context = BenchContext::start(cassie, path)?;
    for sql in [
        "CREATE TABLE bench_documents (id TEXT, title TEXT, score INT)",
        "INSERT INTO bench_documents VALUES ('one', 'title-1', 1)",
    ] {
        context.cassie.execute_sql(&context.session, sql, vec![])?;
    }
    Ok(context)
}

fn listener(runtime: &Runtime) -> (TcpListener, SocketAddr) {
    let listener = runtime
        .block_on(TcpListener::bind("127.0.0.1:0"))
        .expect("bind fixture listener");
    let address = listener.local_addr().expect("fixture address");
    (listener, address)
}

fn run<T>(runtime: &Runtime, operation: impl std::future::Future<Output = T>) -> T {
    runtime.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(10), operation)
            .await
            .expect("finish the transport fixture operation before the deadline")
    })
}

#[test]
fn should_start_the_transport_fixture_with_an_empty_bootstrap_password() {
    // Arrange
    let runtime = runtime();
    let directory = IsolatedDataDir::new("tier5-transport-empty-password");
    let path = directory.path().join("transport");
    let mut config = config_without_password();
    assert_eq!(config.password.len(), 0);
    let identity = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])
        .expect("HTTPS fixture identity");
    config.rest_tls_cert_pem = Some(identity.cert.pem());
    config.rest_tls_key_pem = Some(identity.signing_key.serialize_pem());

    // Act
    let fixture = TransportFixture::prepare_networked(
        &runtime,
        path.clone(),
        None,
        config,
        &TransportListeners {
            pgwire: true,
            http: true,
            pool_clients: Some(1),
        },
        |path, config, observe_open| {
            let context = disk_context(path, &config, observe_open)?;
            let values = (2..=20)
                .map(|id| format!("('doc-{id}', 'title-1', 1)"))
                .collect::<Vec<_>>()
                .join(", ");
            context.cassie.execute_sql(
                &context.session,
                &format!("INSERT INTO bench_documents VALUES {values}"),
                vec![],
            )?;
            Ok(context)
        },
    )
    .expect("start the Tier 5 fixture with an empty configured password");
    let native = Arc::downgrade(&fixture.storage.context().cassie.midge);
    let pgwire = fixture.pgwire.as_ref().expect("owned PostgreSQL listener");
    let pgwire_address = pgwire.listener_address();
    let http = fixture.http.as_ref().expect("owned HTTP listener");
    let http_address = http.listener_address();
    let pool = fixture.client_pool.as_ref().expect("owned PostgreSQL pool");

    // Assert
    run(&runtime, async {
        assert_eq!(
            pgwire_transport_simple_query(
                pgwire,
                "SELECT id FROM bench_documents WHERE id = 'one' AND title = 'title-1' AND score = 1",
            )
            .await,
            1
        );
        assert_eq!(pgwire_transport_extended_query(pgwire).await, 20);
        assert_eq!(pgwire_transport_binary_query(pgwire).await, 20);
        assert_eq!(pool.query(1).await, 20);
        assert_eq!(pgwire_transport_connection_churn(pgwire).await, 20);
        assert_eq!(pgwire_transport_concurrent_connections(pgwire, 1).await, 20);
        assert_eq!(http_transport_query(http).await, 1);
    });
    fixture.shutdown().expect("retire the networked fixture");
    assert!(native.upgrade().is_none(), "native storage remains owned");
    assert!(TcpStream::connect(pgwire_address).is_err());
    assert!(TcpStream::connect(http_address).is_err());
    assert!(!path.exists(), "closed transport directory was retained");
}

#[test]
fn should_preserve_the_supplied_transport_bootstrap_password() {
    // Arrange
    let runtime = runtime();
    let directory = IsolatedDataDir::new("tier5-transport-supplied-password");
    let password = uuid::Uuid::new_v4().to_string();
    let config = CassieRuntimeConfig {
        password: password.clone(),
        ..config_without_password()
    };

    // Act
    let fixture = TransportFixture::prepare_networked(
        &runtime,
        directory.path().join("transport"),
        None,
        config,
        &TransportListeners {
            pgwire: true,
            http: false,
            pool_clients: None,
        },
        |path, config, observe_open| disk_context(path, &config, observe_open),
    )
    .expect("start the configured Tier 5 fixture");
    let pgwire = fixture.pgwire.as_ref().expect("owned PostgreSQL listener");
    let client_config = tokio_postgres::Config::new()
        .host("127.0.0.1")
        .port(pgwire.listener_address().port())
        .user("root")
        .dbname("postgres")
        .password(password)
        .to_owned();

    // Assert
    run(&runtime, async {
        let (client, driver) = client_config
            .connect(tokio_postgres::NoTls)
            .await
            .expect("authenticate with the supplied password");
        let driver = tokio::spawn(driver);
        let row = client
            .query_one(
                "SELECT title, score FROM bench_documents WHERE id = 'one'",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(row.get::<_, String>(0), "title-1");
        assert_eq!(row.get::<_, i32>(1), 1);
        drop(client);
        driver
            .await
            .expect("join the configured client driver")
            .expect("close the configured client driver");
    });
    fixture.shutdown().expect("retire the configured fixture");
}

#[test]
fn should_release_transport_storage_after_the_listeners_close() {
    // Arrange
    let runtime = runtime();
    let directory = IsolatedDataDir::new("tier5-transport-success");
    let path = directory.path().join("tier5-transport-10k");
    let config = config();
    let mut fixture =
        TransportFixture::prepare(&runtime, path.clone(), None, |path, observe_open| {
            disk_context(path, &config, observe_open)
        })
        .expect("prepare transport storage");
    let native = Arc::downgrade(&fixture.storage.context().cassie.midge);
    let metrics = Arc::clone(fixture.storage.context().cassie.runtime());
    let (pgwire, pgwire_address) = listener(&runtime);
    let (http, http_address) = listener(&runtime);
    fixture.pgwire = Some(
        run(
            &runtime,
            PgwireTransportBenchContext::start_for_listener(
                pgwire,
                Arc::clone(&fixture.storage.context().cassie),
                &config,
            ),
        )
        .expect("start the PostgreSQL fixture"),
    );
    let pool_config = pool_client_config(pgwire_address.port(), &config);
    let mut drivers = Vec::new();
    fixture.client_pool = Some(
        run(
            &runtime,
            prepare_pgwire_client_pool(1, "SELECT 1", async || {
                Ok(tracked_pool_connection(&pool_config, &mut drivers).await)
            }),
        )
        .expect("start the PostgreSQL client pool"),
    );
    fixture.http = Some(
        run(
            &runtime,
            http_transport_for_listener(fixture.storage.context(), http, &config),
        )
        .expect("start the HTTP fixture"),
    );

    // Act
    let rows = run(
        &runtime,
        pgwire_transport_simple_query(
            fixture.pgwire.as_ref().expect("running PostgreSQL fixture"),
            PGWIRE_SIMPLE_QUERY,
        ),
    );
    assert!(path.is_dir(), "the last query needs the data directory");
    fixture.shutdown().expect("shut down the complete fixture");

    // Assert
    assert_eq!(rows, 1);
    assert_eq!(metrics.snapshot().runtime.shutdown_total, 1);
    assert!(native.upgrade().is_none(), "native storage remains owned");
    assert!(drivers[0].is_finished(), "pool driver remains active");
    assert!(TcpStream::connect(pgwire_address).is_err());
    assert!(TcpStream::connect(http_address).is_err());
    assert!(!path.exists(), "closed transport directory was retained");
}

#[test]
fn should_release_partly_started_transport_storage_when_http_login_fails() {
    // Arrange
    let runtime = runtime();
    let directory = IsolatedDataDir::new("tier5-transport-setup");
    let path = directory.path().join("tier5-transport-100k");
    let config = config();
    let (pgwire, pgwire_address) = listener(&runtime);
    let (http, http_address) = listener(&runtime);
    let mut fixture =
        TransportFixture::prepare(&runtime, path.clone(), None, |path, observe_open| {
            disk_context(path, &config, observe_open)
        })
        .expect("prepare transport storage");
    let native = Arc::downgrade(&fixture.storage.context().cassie.midge);
    let metrics = Arc::clone(fixture.storage.context().cassie.runtime());
    let pool_config = pool_client_config(pgwire_address.port(), &config);
    let mut drivers = Vec::new();

    // Act
    let failure = (|| -> Result<(), CassieError> {
        fixture.pgwire = Some(run(
            &runtime,
            PgwireTransportBenchContext::start_for_listener(
                pgwire,
                Arc::clone(&fixture.storage.context().cassie),
                &config,
            ),
        )?);
        fixture.client_pool = Some(run(
            &runtime,
            prepare_pgwire_client_pool(1, "SELECT 1", async || {
                Ok(tracked_pool_connection(&pool_config, &mut drivers).await)
            }),
        )?);
        let mut invalid_login = config.clone();
        invalid_login.password.clear();
        fixture.http = Some(run(
            &runtime,
            http_transport_for_listener(fixture.storage.context(), http, &invalid_login),
        )?);
        Ok(())
    })()
    .expect_err("HTTP setup should fail at authentication");
    drop(fixture);

    // Assert
    assert!(
        failure.to_string().contains("/api/v1/auth/login"),
        "{failure}"
    );
    assert_eq!(metrics.snapshot().runtime.shutdown_total, 1);
    assert!(native.upgrade().is_none(), "native storage remains owned");
    assert!(drivers[0].is_finished(), "pool driver remains active");
    assert!(TcpStream::connect(pgwire_address).is_err());
    assert!(TcpStream::connect(http_address).is_err());
    assert!(
        !path.exists(),
        "partly prepared transport directory was retained"
    );
}

#[test]
fn should_remove_transport_storage_when_scalar_setup_fails() {
    // Arrange
    let runtime = runtime();
    let directory = IsolatedDataDir::new("tier5-transport-scalar-setup");
    let path = directory.path().join("tier5-transport-250k");
    let config = config();

    // Act
    let failure = TransportFixture::prepare(&runtime, path.clone(), None, |path, observe_open| {
        let context = disk_context(path, &config, observe_open)?;
        assert!(context.data_dir.is_dir());
        Err(CassieError::Execution(
            "injected scalar setup failure".to_owned(),
        ))
    })
    .err()
    .expect("return the scalar setup failure");

    // Assert
    assert!(matches!(
        failure,
        CassieError::Execution(message) if message == "injected scalar setup failure"
    ));
    assert!(
        !path.exists(),
        "partial scalar fixture directory was retained"
    );
}

#[test]
fn should_keep_transport_files_while_another_native_owner_is_live() {
    // Arrange
    let runtime = runtime();
    let directory = IsolatedDataDir::new("tier5-transport-retained-storage");
    let path = directory.path().join("tier5-transport-retained");
    let config = config();
    let fixture = TransportFixture::prepare(&runtime, path.clone(), None, |path, observe_open| {
        disk_context(path, &config, observe_open)
    })
    .expect("prepare transport storage");
    let surviving_owner = Arc::clone(&fixture.storage.context().cassie.midge);

    // Act
    let failure = fixture
        .shutdown()
        .expect_err("another owner prevents native storage shutdown");

    // Assert
    assert!(failure
        .to_string()
        .contains("requires exclusive adapter ownership"));
    assert!(path.is_dir());
    drop(surviving_owner);
}

#[test]
fn should_keep_partial_scalar_files_while_another_native_owner_is_live() {
    // Arrange
    let runtime = runtime();
    let directory = IsolatedDataDir::new("tier5-transport-partial-owner");
    let path = directory.path().join("tier5-transport-partial");
    let config = config();
    let mut surviving_owner = None;

    // Act
    let failure = TransportFixture::prepare(&runtime, path.clone(), None, |path, observe_open| {
        let context = disk_context(path, &config, observe_open)?;
        surviving_owner = Some(Arc::clone(&context.cassie.midge));
        Err(CassieError::Execution(
            "injected scalar setup failure".to_owned(),
        ))
    })
    .err()
    .expect("retain the original scalar setup failure");

    // Assert
    assert!(matches!(
        failure,
        CassieError::Execution(message) if message == "injected scalar setup failure"
    ));
    assert!(path.is_dir());
    drop(surviving_owner.expect("scalar setup opened native storage"));
}

#[test]
fn should_keep_native_files_when_local_construction_fails_before_observation() {
    // Arrange
    let runtime = runtime();
    let directory = IsolatedDataDir::new("tier5-transport-constructor-failure");
    let path = directory.path().join("transport");
    std::fs::create_dir_all(&path).expect("allocate the empty benchmark directory");
    let mut config = config();
    config.embeddings = EmbeddingsRuntimeConfig::Local(LocalRuntimeConfig {
        model: String::new(),
        dimensions: 2,
    });
    let mut observed = false;

    // Act
    let failure = TransportFixture::prepare(&runtime, path.clone(), None, |path, observe_open| {
        disk_context(path, &config, |cassie| {
            observed = true;
            observe_open(cassie);
        })
    })
    .err()
    .expect("return the original local constructor error");

    // Assert
    assert!(matches!(
        failure,
        CassieError::InvalidEmbedding(message) if message == "local embedding model is required"
    ));
    assert!(!observed, "the constructor returned an opened Cassie");
    assert!(path.join("FORMAT").is_file(), "native files were removed");
}

#[test]
fn should_remove_the_empty_directory_when_local_construction_refuses_configuration() {
    // Arrange
    let runtime = runtime();
    let directory = IsolatedDataDir::new("tier5-transport-preopen-failure");
    let path = directory.path().join("transport");
    std::fs::create_dir_all(&path).expect("allocate the empty benchmark directory");
    let mut config = config();
    config.limits.pgwire_max_connections = usize::MAX;

    // Act
    let failure = TransportFixture::prepare(&runtime, path.clone(), None, |path, observe_open| {
        disk_context(path, &config, observe_open)
    })
    .err()
    .expect("return the original local configuration error");

    // Assert
    assert!(matches!(
        failure,
        CassieError::Configuration(message) if message.contains("CASSIE_PGWIRE_MAX_CONNECTIONS")
    ));
    assert!(!path.exists(), "the empty directory was retained");
}
