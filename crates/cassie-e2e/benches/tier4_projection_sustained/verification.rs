use serde::Serialize;
use std::path::Path;
use tokio_postgres::{Client, SimpleQueryMessage};

use super::client::{ClientReport, Writer, PAYLOAD};
use super::fixture::{scalar, Fixture};

#[derive(Serialize)]
pub struct Progress {
    pub owner: i64,
    pub expected: u64,
    pub checkpoint: i64,
    pub rows: i64,
    pub min_sequence: Option<i64>,
    pub max_sequence: Option<i64>,
    pub exact_sequences_and_payloads: bool,
    pub matches: bool,
}

pub struct Recovery {
    pub progress: Vec<Progress>,
    pub replayed: Option<Vec<Progress>>,
}

impl Recovery {
    pub fn valid(&self) -> bool {
        self.progress.iter().all(|item| item.matches)
            && self
                .replayed
                .as_ref()
                .is_some_and(|items| items.iter().all(|item| item.matches))
    }
}

pub async fn recover(
    fixture: Fixture,
    reports: &[ClientReport],
    eligible: bool,
) -> Result<Recovery, Box<dyn std::error::Error>> {
    let (admin, connection) = fixture.connect().await?;
    let recovered_progress = progress(&admin, reports).await;
    drop(admin);
    connection.await??;
    let recovered_progress = recovered_progress?;
    let replayed = if eligible && recovered_progress.iter().all(|item| item.matches) {
        Some(replay_next(&fixture, reports).await?)
    } else {
        None
    };
    fixture.close().await?;
    Ok(Recovery {
        progress: recovered_progress,
        replayed,
    })
}

pub async fn reopen(
    path: &Path,
    reports: &[ClientReport],
    eligible: bool,
) -> Result<Recovery, Box<dyn std::error::Error>> {
    recover(Fixture::open(path).await?, reports, eligible).await
}

pub async fn progress(
    client: &Client,
    reports: &[ClientReport],
) -> Result<Vec<Progress>, Box<dyn std::error::Error>> {
    let mut result = Vec::with_capacity(reports.len());
    for report in reports {
        let owner = report.owner;
        let checkpoint = scalar(
            client,
            &format!("SELECT position FROM sustained_projection_checkpoint WHERE owner = {owner}"),
        )
        .await?;
        let expected = i64::try_from(report.acknowledged)?;
        let messages = client
            .simple_query(&format!(
            "SELECT seq, payload FROM sustained_projection_rows WHERE owner = {owner} ORDER BY seq"
        ))
            .await?;
        let mut rows = 0;
        let mut min_sequence = None;
        let mut max_sequence = None;
        let mut exact_sequences_and_payloads = true;
        for message in messages {
            if let SimpleQueryMessage::Row(row) = message {
                rows += 1;
                let sequence = row
                    .get(0)
                    .ok_or_else(|| std::io::Error::other("NULL projection sequence"))?
                    .parse::<i64>()?;
                min_sequence.get_or_insert(sequence);
                max_sequence = Some(sequence);
                exact_sequences_and_payloads &= sequence == rows && row.get(1) == Some(PAYLOAD);
            }
        }
        result.push(Progress {
            owner,
            expected: report.acknowledged,
            checkpoint,
            rows,
            min_sequence,
            max_sequence,
            exact_sequences_and_payloads,
            matches: checkpoint == expected && rows == expected && exact_sequences_and_payloads,
        });
    }
    let rows = scalar(client, "SELECT COUNT(*) FROM sustained_projection_rows").await?;
    let checkpoints = scalar(
        client,
        "SELECT COUNT(*) FROM sustained_projection_checkpoint",
    )
    .await?;
    if rows != result.iter().map(|item| item.rows).sum::<i64>()
        || checkpoints != i64::try_from(reports.len())?
    {
        return Err(std::io::Error::other("unexpected projection row or checkpoint owner").into());
    }
    Ok(result)
}

pub async fn replay_next(
    fixture: &Fixture,
    reports: &[ClientReport],
) -> Result<Vec<Progress>, Box<dyn std::error::Error>> {
    for report in reports {
        let (client, connection) = fixture.connect().await?;
        let writer = Writer::prepare(report.owner, client, connection).await?;
        writer
            .transaction(i64::try_from(report.acknowledged + 1)?)
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        drop(writer.insert);
        drop(writer.checkpoint);
        drop(writer.client);
        writer.connection.await??;
    }
    let expected: Vec<ClientReport> = reports
        .iter()
        .map(|report| ClientReport {
            owner: report.owner,
            attempted: report.attempted,
            acknowledged: report.acknowledged + 1,
            error: None,
            samples_ns: Vec::new(),
            samples_dropped: 0,
        })
        .collect();
    let (client, connection) = fixture.connect().await?;
    let result = progress(&client, &expected).await;
    drop(client);
    connection.await??;
    result
}
