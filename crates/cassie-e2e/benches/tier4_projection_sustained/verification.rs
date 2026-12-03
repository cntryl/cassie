use serde::Serialize;
use tokio_postgres::Client;

use super::client::{ClientReport, Writer};
use super::fixture::{scalar, Fixture};

#[derive(Serialize)]
pub struct Progress {
    pub owner: i64,
    pub expected: u64,
    pub checkpoint: i64,
    pub rows: i64,
    pub min_sequence: Option<i64>,
    pub max_sequence: Option<i64>,
    pub matches: bool,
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
        let rows = scalar(
            client,
            &format!("SELECT COUNT(*) FROM sustained_projection_rows WHERE owner = {owner}"),
        )
        .await?;
        let expected = i64::try_from(report.acknowledged)?;
        let (min_sequence, max_sequence) = if expected == 0 {
            (None, None)
        } else {
            let min = scalar(
                client,
                &format!("SELECT MIN(seq) FROM sustained_projection_rows WHERE owner = {owner}"),
            )
            .await?;
            let max = scalar(
                client,
                &format!("SELECT MAX(seq) FROM sustained_projection_rows WHERE owner = {owner}"),
            )
            .await?;
            (Some(min), Some(max))
        };
        let range_matches = if expected == 0 {
            min_sequence.is_none() && max_sequence.is_none()
        } else {
            min_sequence == Some(1) && max_sequence == Some(expected)
        };
        result.push(Progress {
            owner,
            expected: report.acknowledged,
            checkpoint,
            rows,
            min_sequence,
            max_sequence,
            matches: checkpoint == expected && rows == expected && range_matches,
        });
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
