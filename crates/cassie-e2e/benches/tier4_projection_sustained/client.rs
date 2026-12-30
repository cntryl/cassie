use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::Barrier;
use tokio_postgres::{Client, Statement};

const MAX_RETAINED_SAMPLES_PER_CLIENT: usize = 20_000;
const TRANSACTION_HANG_GUARD: Duration = Duration::from_secs(60);
const CONNECTION_HANG_GUARD: Duration = Duration::from_secs(5);
pub const PAYLOAD: &str = "title";

#[derive(Deserialize, Serialize)]
pub struct ClientReport {
    pub owner: i64,
    pub attempted: u64,
    pub acknowledged: u64,
    pub error: Option<String>,
    pub samples_ns: Vec<String>,
    pub samples_dropped: u64,
}

pub struct Writer {
    pub owner: i64,
    pub client: Client,
    pub connection: tokio::task::JoinHandle<Result<(), tokio_postgres::Error>>,
    pub insert: Statement,
    pub checkpoint: Statement,
}

impl Writer {
    pub async fn prepare(
        owner: i64,
        client: Client,
        connection: tokio::task::JoinHandle<Result<(), tokio_postgres::Error>>,
    ) -> Result<Self, tokio_postgres::Error> {
        let insert = client
            .prepare(
                "INSERT INTO sustained_projection_rows (owner, seq, payload) VALUES ($1, $2, $3)",
            )
            .await?;
        let checkpoint = client
            .prepare("UPDATE sustained_projection_checkpoint SET position = $1 WHERE owner = $2")
            .await?;
        Ok(Self {
            owner,
            client,
            connection,
            insert,
            checkpoint,
        })
    }

    pub async fn transaction(
        &self,
        sequence: i64,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.client.batch_execute("BEGIN").await?;
        self.client
            .batch_execute("SET LOCAL cassie.projection_write_mode = 'replayable'")
            .await?;
        if self
            .client
            .execute(&self.insert, &[&self.owner, &sequence, &PAYLOAD])
            .await?
            != 1
        {
            return Err(std::io::Error::other("projection insert did not affect one row").into());
        }
        if self
            .client
            .execute(&self.checkpoint, &[&sequence, &self.owner])
            .await?
            != 1
        {
            return Err(std::io::Error::other("checkpoint update did not affect one row").into());
        }
        self.client.batch_execute("COMMIT").await?;
        Ok(())
    }

    pub async fn run(self, barrier: Arc<Barrier>, duration: Duration) -> ClientReport {
        barrier.wait().await;
        let deadline = Instant::now() + duration;
        let mut report = ClientReport {
            owner: self.owner,
            attempted: 0,
            acknowledged: 0,
            error: None,
            samples_ns: Vec::new(),
            samples_dropped: 0,
        };
        while Instant::now() < deadline {
            report.attempted += 1;
            let sequence = i64::try_from(report.acknowledged + 1).expect("sequence fits i64");
            let started = Instant::now();
            match tokio::time::timeout(TRANSACTION_HANG_GUARD, self.transaction(sequence)).await {
                Ok(Ok(())) => {
                    report.acknowledged += 1;
                    if report.samples_ns.len() < MAX_RETAINED_SAMPLES_PER_CLIENT {
                        report
                            .samples_ns
                            .push(started.elapsed().as_nanos().to_string());
                    } else {
                        report.samples_dropped += 1;
                    }
                }
                outcome => {
                    report.error = Some(match outcome {
                        Ok(Err(error)) => format!("{error:?}"),
                        Err(_) => "transaction hang guard expired".to_owned(),
                        Ok(Ok(())) => unreachable!(),
                    });
                    let _ = tokio::time::timeout(
                        CONNECTION_HANG_GUARD,
                        self.client.batch_execute("ROLLBACK"),
                    )
                    .await;
                    break;
                }
            }
        }
        drop(self.insert);
        drop(self.checkpoint);
        drop(self.client);
        let mut connection = self.connection;
        let connection_error =
            match tokio::time::timeout(CONNECTION_HANG_GUARD, &mut connection).await {
                Ok(Ok(Ok(()))) => None,
                Ok(Ok(Err(error))) => Some(format!("connection: {error:?}")),
                Ok(Err(error)) => Some(format!("connection task: {error:?}")),
                Err(_) => {
                    connection.abort();
                    let _ = connection.await;
                    Some("connection shutdown hang guard expired".to_owned())
                }
            };
        if let Some(error) = connection_error {
            report.error = Some(match report.error {
                Some(existing) => format!("{existing}; {error}"),
                None => error,
            });
        }
        report
    }
}
