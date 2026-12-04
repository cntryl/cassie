use cassie::shutdown::Shutdown;
use cassie::{Cassie, CassieError, CassieRuntimeConfig};
use std::sync::Arc;

mod observability;
mod server_resources;
#[cfg(test)]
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

    let result = (|| {
        let mut config = CassieRuntimeConfig::from_server_env()?;
        server_resources::configure(&mut config)?;
        let data_dir =
            std::env::var("CASSIE_STORAGE_PATH").unwrap_or_else(|_| "./.cassie".to_string());
        let cassie = Arc::new(Cassie::new_with_data_dir_and_config(
            data_dir,
            config.clone(),
        )?);
        let native_memory = cassie.midge.native_memory_configuration();
        tracing::info!(
            storage_mode = native_memory.mode,
            storage_memory_budget_bytes = native_memory.total,
            storage_memtable_size_bytes = native_memory.memtable_limit,
            "Opened storage with effective native memory limits"
        );
        metrics = {
            let _runtime = runtime.enter();
            observability::metrics::init(cassie.runtime())
        };
        runtime.block_on(run(cassie, config))
    })();
    observability::metrics::shutdown(metrics);
    observability::shutdown(traces);
    result
}

async fn run(cassie: Arc<Cassie>, config: CassieRuntimeConfig) -> Result<(), CassieError> {
    if let Err(error) = cassie.startup() {
        drop_cassie(cassie).await?;
        return Err(error);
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
            signal = shutdown_signal() => {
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

async fn shutdown_signal() -> Result<(), CassieError> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};

        let mut terminate = signal(SignalKind::terminate())
            .map_err(|error| CassieError::Execution(error.to_string()))?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => {
                result.map_err(|error| CassieError::Execution(error.to_string()))?;
            }
            _ = terminate.recv() => {}
        }

        Ok(())
    }

    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c()
            .await
            .map_err(|error| CassieError::Execution(error.to_string()))?;
        Ok(())
    }
}
