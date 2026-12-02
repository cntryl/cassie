use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::Barrier;
use tokio_postgres::{Client, Statement};

#[derive(Serialize)]
pub struct ClientReport {
    pub owner: i64,
    pub attempted: u64,
    pub acknowledged: u64,
    pub error: Option<String>,
    pub samples_ns: Vec<String>,
}

pub struct Writer {
    pub owner: i64,
    pub client: Client,
    pub connection: tokio::task::JoinHandle<()>,
    pub insert: Statement,
    pub checkpoint: Statement,
}

impl Writer {
    pub async fn prepare(
        owner: i64,
        client: Client,
        connection: tokio::task::JoinHandle<()>,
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
            .execute(&self.insert, &[&self.owner, &sequence, &"title"])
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
        };
        while Instant::now() < deadline {
            report.attempted += 1;
            let sequence = i64::try_from(report.acknowledged + 1).expect("sequence fits i64");
            let started = Instant::now();
            match self.transaction(sequence).await {
                Ok(()) => {
                    report.acknowledged += 1;
                    report
                        .samples_ns
                        .push(started.elapsed().as_nanos().to_string());
                }
                Err(error) => {
                    report.error = Some(format!("{error:?}"));
                    let _ = self.client.batch_execute("ROLLBACK").await;
                    break;
                }
            }
        }
        drop(self.insert);
        drop(self.checkpoint);
        drop(self.client);
        let _ = self.connection.await;
        report
    }
}
