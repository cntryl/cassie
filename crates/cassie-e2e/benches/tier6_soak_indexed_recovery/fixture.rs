use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::shutdown::Shutdown;
use cassie_runtime::CassieError;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_postgres::{Client, NoTls};

pub(super) const OPERATION_TIMEOUT: Duration = Duration::from_secs(60);

pub(super) struct Fixture<'config> {
    pub(super) cassie: Arc<Cassie>,
    pub(super) config: &'config CassieRuntimeConfig,
    address: SocketAddr,
    shutdown: Arc<Shutdown>,
    server: JoinHandle<Result<(), CassieError>>,
}

impl<'config> Fixture<'config> {
    pub(super) async fn open(
        path: &Path,
        config: &'config CassieRuntimeConfig,
        bind: impl Future<Output = std::io::Result<TcpListener>>,
    ) -> Result<(Self, Client), CassieError> {
        let cassie = Arc::new(Cassie::new_local_with_data_dir_and_config(
            path,
            config.clone(),
        )?);
        let result = async {
            cassie.startup()?;
            let listener = bind.await.map_err(execution_error)?;
            Self::start(listener, &cassie, config).await
        }
        .await;
        if result.is_err() {
            let _ = close_storage(cassie).await;
        }
        result
    }

    async fn start(
        listener: TcpListener,
        cassie: &Arc<Cassie>,
        config: &'config CassieRuntimeConfig,
    ) -> Result<(Self, Client), CassieError> {
        let address = listener.local_addr().map_err(execution_error)?;
        let shutdown = Arc::new(Shutdown::new());
        let mut server = Box::pin(cassie::pgwire::server::run_with_listener_and_shutdown(
            listener,
            Arc::clone(cassie),
            config.clone(),
            Arc::clone(&shutdown),
        ));
        let client = tokio::select! {
            biased;
            result = &mut server => {
                return Err(result.err().unwrap_or_else(|| CassieError::Execution(
                    "indexed soak server exited before becoming ready".to_owned(),
                )));
            }
            result = tokio::time::timeout(OPERATION_TIMEOUT, connect(address, config)) => {
                match result {
                    Ok(connected) => connected,
                    Err(_) => Err(CassieError::Execution(
                        "indexed soak client startup timed out".to_owned(),
                    )),
                }
            }
        };
        match client {
            Ok(client) => Ok((
                Self {
                    cassie: Arc::clone(cassie),
                    config,
                    address,
                    shutdown,
                    server: tokio::spawn(server),
                },
                client,
            )),
            Err(error) => {
                shutdown.request();
                let _ = tokio::time::timeout(OPERATION_TIMEOUT, &mut server).await;
                Err(error)
            }
        }
    }

    pub(super) async fn connect(&self) -> Client {
        connect(self.address, self.config)
            .await
            .expect("connect indexed soak client")
    }

    pub(super) async fn shutdown(self) {
        self.shutdown.request();
        tokio::time::timeout(OPERATION_TIMEOUT, self.server)
            .await
            .expect("pgwire shutdown deadline")
            .expect("join pgwire server")
            .expect("stop pgwire server");
        close_storage(self.cassie)
            .await
            .expect("shut down storage and release its writer lease");
    }
}

async fn connect(address: SocketAddr, config: &CassieRuntimeConfig) -> Result<Client, CassieError> {
    let (client, connection) = tokio_postgres::Config::new()
        .host("127.0.0.1")
        .port(address.port())
        .user("root")
        .dbname(&config.database)
        .password(&config.password)
        .connect_timeout(OPERATION_TIMEOUT)
        .connect(NoTls)
        .await
        .map_err(execution_error)?;
    tokio::spawn(async move { connection.await.expect("drive indexed soak connection") });
    Ok(client)
}

async fn close_storage(cassie: Arc<Cassie>) -> Result<(), CassieError> {
    tokio::time::timeout(OPERATION_TIMEOUT, async {
        while Arc::strong_count(&cassie) != 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(|_| {
        CassieError::Execution("drain pgwire handlers before closing storage".to_owned())
    })?;
    if cassie.metrics()["pgwire"]["active_sessions"].as_u64() != Some(0) {
        return Err(CassieError::Execution(
            "indexed soak still owns pgwire sessions after handler drain".to_owned(),
        ));
    }
    cassie.shutdown();
    let storage = Arc::clone(&cassie.midge);
    drop(cassie);
    tokio::task::spawn_blocking(move || storage.shutdown_owned_for_test(OPERATION_TIMEOUT))
        .await
        .map_err(execution_error)?
        .map_err(execution_error)
}

fn execution_error(error: impl std::fmt::Display) -> CassieError {
    CassieError::Execution(error.to_string())
}
