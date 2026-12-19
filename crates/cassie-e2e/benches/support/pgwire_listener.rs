use std::sync::Arc;
use std::time::Duration;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::shutdown::Shutdown;
use cassie_runtime::CassieError;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_postgres::{Client, NoTls};

pub(crate) struct PgwireListener {
    port: u16,
    shutdown: Arc<Shutdown>,
    task: Option<JoinHandle<Result<(), CassieError>>>,
}

impl PgwireListener {
    pub(crate) async fn start(
        listener: TcpListener,
        cassie: Arc<Cassie>,
        config: &CassieRuntimeConfig,
    ) -> Result<(Self, Client, JoinHandle<()>), CassieError> {
        let port = listener
            .local_addr()
            .map_err(|error| CassieError::Execution(error.to_string()))?
            .port();
        let shutdown = Arc::new(Shutdown::new());
        // Poll startup with the client handshake before moving the server into
        // a background task. Early errors and cancellation both drop the listener.
        let mut server = Box::pin(cassie::pgwire::server::run_with_listener_and_shutdown(
            listener,
            cassie,
            config.clone(),
            Arc::clone(&shutdown),
        ));
        let client_config = PgwireClientConfig::new(port, config);
        let (client, connection) = tokio::select! {
            biased;
            result = &mut server => {
                return Err(result.err().unwrap_or_else(|| CassieError::Execution(
                    "pgwire benchmark server exited before becoming ready".to_owned(),
                )));
            }
            result = tokio::time::timeout(Duration::from_secs(5), client_config.connect()) => {
                result.map_err(|_| CassieError::Execution(
                    format!("pgwire benchmark startup timed out on port {port}"),
                ))??
            }
        };
        Ok((
            Self {
                port,
                shutdown,
                task: Some(tokio::spawn(server)),
            },
            client,
            connection,
        ))
    }

    pub(crate) async fn start_with_setup<T>(
        listener: TcpListener,
        cassie: Arc<Cassie>,
        config: &CassieRuntimeConfig,
        setup: impl AsyncFnOnce(&Client, u16) -> Result<T, CassieError>,
    ) -> Result<(Self, Client, JoinHandle<()>, T), CassieError> {
        let (mut server, client, connection) = Self::start(listener, cassie, config).await?;
        match setup(&client, server.port()).await {
            Ok(prepared) => Ok((server, client, connection, prepared)),
            Err(error) => {
                drop(client);
                connection.abort();
                let _ = connection.await;
                let _ = server.shutdown().await;
                Err(error)
            }
        }
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    pub(crate) async fn shutdown(&mut self) -> Result<(), CassieError> {
        self.shutdown.request();
        let Some(task) = &mut self.task else {
            return Ok(());
        };
        if let Ok(result) = tokio::time::timeout(Duration::from_secs(2), &mut *task).await {
            self.task = None;
            result.map_err(|error| CassieError::Execution(error.to_string()))?
        } else {
            task.abort();
            let _ = task.await;
            self.task = None;
            Err(CassieError::Execution(
                "pgwire benchmark server shutdown timed out".to_owned(),
            ))
        }
    }
}

impl Drop for PgwireListener {
    fn drop(&mut self) {
        self.shutdown.request();
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

pub(super) struct PgwireClientConfig {
    port: u16,
    database: String,
    password: String,
}

impl PgwireClientConfig {
    pub(super) fn new(port: u16, config: &CassieRuntimeConfig) -> Self {
        Self {
            port,
            database: config.database.clone(),
            password: config.password.clone(),
        }
    }

    pub(super) async fn connect(&self) -> Result<(Client, JoinHandle<()>), CassieError> {
        let mut client_config = tokio_postgres::Config::new();
        client_config
            .host("127.0.0.1")
            .port(self.port)
            .user("root")
            .dbname(&self.database);
        if !self.password.is_empty() {
            client_config.password(&self.password);
        }
        let (client, connection) = client_config.connect(NoTls).await.map_err(|error| {
            CassieError::Execution(format!(
                "{error:?} (hosts={:?}, ports={:?})",
                client_config.get_hosts(),
                client_config.get_ports()
            ))
        })?;
        let connection = tokio::spawn(async move {
            connection
                .await
                .expect("tokio-postgres connection should stay healthy");
        });
        Ok((client, connection))
    }
}
