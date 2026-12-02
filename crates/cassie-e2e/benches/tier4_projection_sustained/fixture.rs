use std::path::Path;
use std::sync::Arc;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::shutdown::Shutdown;
use tokio_postgres::{Client, NoTls};

pub struct Fixture {
    cassie: Arc<Cassie>,
    shutdown: Arc<Shutdown>,
    server: tokio::task::JoinHandle<Result<(), cassie::app::CassieError>>,
    pub address: std::net::SocketAddr,
    pub config: CassieRuntimeConfig,
}

impl Fixture {
    pub async fn open(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let config = CassieRuntimeConfig {
            password: "sustained-benchmark".to_owned(),
            auth_user_attempts_per_minute: 1_000,
            auth_ip_attempts_per_minute: 1_000,
            ..CassieRuntimeConfig::default()
        };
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
            cassie,
            shutdown,
            server,
            address,
            config,
        })
    }

    pub async fn connect(
        &self,
    ) -> Result<(Client, tokio::task::JoinHandle<()>), tokio_postgres::Error> {
        let (client, connection) = tokio_postgres::Config::new()
            .host("127.0.0.1")
            .port(self.address.port())
            .user("root")
            .password(&self.config.password)
            .dbname(&self.config.database)
            .connect(NoTls)
            .await?;
        let handle = tokio::spawn(async move {
            if let Err(error) = connection.await {
                eprintln!("sustained pgwire connection failed: {error:?}");
            }
        });
        Ok((client, handle))
    }

    pub async fn close(self) -> Result<(), Box<dyn std::error::Error>> {
        self.shutdown.request();
        self.server.await??;
        self.cassie.shutdown();
        Ok(())
    }
}

pub async fn scalar(client: &Client, sql: &str) -> Result<i64, Box<dyn std::error::Error>> {
    let messages = client.simple_query(sql).await?;
    let value = messages
        .iter()
        .find_map(|message| match message {
            tokio_postgres::SimpleQueryMessage::Row(row) => row.get(0),
            _ => None,
        })
        .ok_or_else(|| std::io::Error::other("missing scalar result"))?;
    Ok(value.parse()?)
}
