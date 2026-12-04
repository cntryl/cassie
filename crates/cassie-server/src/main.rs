use cassie::shutdown::Shutdown;
use cassie::{Cassie, CassieError, CassieRuntimeConfig};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

mod observability;
mod server_resources;
mod server_storage;

fn main() -> Result<(), CassieError> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| CassieError::Execution(format!("Tokio runtime setup failed: {error}")))?;
    let traces = {
        let _runtime = runtime.enter();
        observability::init()
    };
    let mut metrics = None;

    let result = runtime.block_on(async {
        let mut config = CassieRuntimeConfig::from_server_env()?;
        server_resources::configure(&mut config)?;
        let data_dir =
            std::env::var("CASSIE_STORAGE_PATH").unwrap_or_else(|_| "./.cassie".to_string());
        let storage_config = config.clone();
        let mut stop = std::pin::pin!(shutdown_signal()?);
        let opened = server_storage::open_with_retry(
            move || Cassie::try_open_for_server(&data_dir, storage_config.clone()),
            stop.as_mut(),
            server_storage::CLOUD_WRITER_LEASE_GRACE,
        )
        .await?;
        let Some(cassie) = opened.map(Arc::new) else {
            return Ok(());
        };
        let native_memory = cassie.midge.native_memory_configuration();
        tracing::info!(
            storage_mode = native_memory.mode,
            storage_memory_budget_bytes = native_memory.total,
            storage_memtable_size_bytes = native_memory.memtable_limit,
            "Opened storage with effective native memory limits"
        );
        metrics = observability::metrics::init(cassie.runtime());
        run(cassie, config, stop).await
    });
    observability::metrics::shutdown(metrics);
    observability::shutdown(traces);
    result
}

async fn run(
    cassie: Arc<Cassie>,
    config: CassieRuntimeConfig,
    mut stop: Pin<&mut impl Future<Output = Result<(), CassieError>>>,
) -> Result<(), CassieError> {
    if let Some(signal) = observed_shutdown(stop.as_mut()).await {
        drop_cassie(cassie).await?;
        return signal;
    }
    if let Err(error) = cassie.startup() {
        drop_cassie(cassie).await?;
        return Err(error);
    }

    if let Some(signal) = observed_shutdown(stop.as_mut()).await {
        drop_cassie(cassie).await?;
        return signal;
    }

    let shutdown = Arc::new(Shutdown::new());
    let mut pgwire = tokio::spawn(cassie::pgwire::server::run_with_shutdown(
        config.pgwire_listen.clone(),
        cassie.clone(),
        config.clone(),
        shutdown.clone(),
    ));
    let mut rest = tokio::spawn(cassie::rest::router::run_with_shutdown_and_admin_ui_dir(
        config.rest_listen.clone(),
        cassie.as_ref().clone(),
        shutdown.clone(),
        config.admin_ui_dir.clone().into(),
    ));

    let result = async {
        tokio::select! {
            pgwire_result = &mut pgwire => {
                shutdown.request();
                let pgwire_result = pgwire_result.map_err(|error| CassieError::Execution(error.to_string()))?;
                let rest_result = join_server(rest).await;
                pgwire_result?;
                rest_result?;
                Ok(())
            }
            rest_result = &mut rest => {
                shutdown.request();
                let rest_result = rest_result.map_err(|error| CassieError::Execution(error.to_string()))?;
                let pgwire_result = join_server(pgwire).await;
                rest_result?;
                pgwire_result?;
                Ok(())
            }
            signal = &mut stop => {
                signal?;
                shutdown.request();
                join_server(pgwire).await?;
                join_server(rest).await?;
                Ok(())
            }
        }
    }
    .await;

    drop_cassie(cassie).await?;
    result
}

async fn observed_shutdown(
    stop: Pin<&mut impl Future<Output = Result<(), CassieError>>>,
) -> Option<Result<(), CassieError>> {
    tokio::select! {
        biased;
        signal = stop => Some(signal),
        () = std::future::ready(()) => None,
    }
}

async fn drop_cassie(cassie: Arc<Cassie>) -> Result<(), CassieError> {
    cassie.shutdown();
    tokio::task::spawn_blocking(move || drop(cassie))
        .await
        .map_err(|error| CassieError::Execution(format!("Cassie shutdown task failed: {error}")))
}

async fn join_server(
    handle: tokio::task::JoinHandle<Result<(), CassieError>>,
) -> Result<(), CassieError> {
    handle
        .await
        .map_err(|error| CassieError::Execution(error.to_string()))?
}

fn shutdown_signal() -> Result<impl Future<Output = Result<(), CassieError>>, CassieError> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};

        let mut terminate = signal(SignalKind::terminate())
            .map_err(|error| CassieError::Execution(error.to_string()))?;
        let mut interrupt = signal(SignalKind::interrupt())
            .map_err(|error| CassieError::Execution(error.to_string()))?;
        Ok(async move {
            tokio::select! {
                _ = interrupt.recv() => Ok(()),
                _ = terminate.recv() => Ok(()),
            }
        })
    }

    #[cfg(not(unix))]
    {
        Ok(async {
            tokio::signal::ctrl_c()
                .await
                .map_err(|error| CassieError::Execution(error.to_string()))
        })
    }
}
