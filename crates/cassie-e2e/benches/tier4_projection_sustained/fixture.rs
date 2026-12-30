use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::shutdown::Shutdown;
use tokio_postgres::{Client, NoTls};

struct EmbeddedServer {
    cassie: Arc<Cassie>,
    shutdown: Arc<Shutdown>,
    server: tokio::task::JoinHandle<Result<(), cassie_runtime::CassieError>>,
}

pub struct Fixture {
    embedded: Option<EmbeddedServer>,
    address: SocketAddr,
    config: CassieRuntimeConfig,
}

impl Fixture {
    fn config() -> CassieRuntimeConfig {
        CassieRuntimeConfig {
            password: "sustained-benchmark".to_owned(),
            auth_user_attempts_per_minute: 1_000,
            auth_ip_attempts_per_minute: 1_000,
            ..CassieRuntimeConfig::default()
        }
    }

    pub fn remote(address: SocketAddr) -> Self {
        Self {
            embedded: None,
            address,
            config: Self::config(),
        }
    }

    pub async fn open(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let config = Self::config();
        let cassie = Arc::new(Cassie::new_local_with_data_dir_and_config(
            path,
            config.clone(),
        )?);
        cassie.startup()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let shutdown = Arc::new(Shutdown::new());
        let server = tokio::spawn(cassie::pgwire::server::run_with_listener_and_shutdown(
            listener,
            Arc::clone(&cassie),
            config.clone(),
            Arc::clone(&shutdown),
        ));
        Ok(Self {
            embedded: Some(EmbeddedServer {
                cassie,
                shutdown,
                server,
            }),
            address,
            config,
        })
    }

    pub async fn connect(
        &self,
    ) -> Result<
        (
            Client,
            tokio::task::JoinHandle<Result<(), tokio_postgres::Error>>,
        ),
        tokio_postgres::Error,
    > {
        let (client, connection) = tokio_postgres::Config::new()
            .host(self.address.ip().to_string())
            .port(self.address.port())
            .user("root")
            .password(&self.config.password)
            .dbname(&self.config.database)
            .connect(NoTls)
            .await?;
        let handle = tokio::spawn(connection);
        Ok((client, handle))
    }

    pub async fn close(self) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(embedded) = self.embedded {
            embedded.shutdown.request();
            embedded.server.await??;
            embedded.cassie.shutdown();
        }
        Ok(())
    }
}

pub async fn scalar(client: &Client, sql: &str) -> Result<i64, Box<dyn std::error::Error>> {
    let messages = client.simple_query(sql).await?;
    let mut rows = messages.iter().filter_map(|message| match message {
        tokio_postgres::SimpleQueryMessage::Row(row) => Some(row.get(0)),
        _ => None,
    });
    let value = rows
        .next()
        .flatten()
        .ok_or_else(|| std::io::Error::other("missing scalar result"))?;
    if rows.next().is_some() {
        return Err(std::io::Error::other("expected exactly one scalar row").into());
    }
    Ok(value.parse()?)
}
