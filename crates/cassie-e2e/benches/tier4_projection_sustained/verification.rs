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
    pub final_row_present: bool,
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
        let final_row_present = if report.acknowledged == 0 {
            true
        } else {
            scalar(client, &format!("SELECT COUNT(*) FROM sustained_projection_rows WHERE owner = {owner} AND seq = {}", report.acknowledged)).await? == 1
        };
        let expected = i64::try_from(report.acknowledged)?;
        result.push(Progress {
            owner,
            expected: report.acknowledged,
            checkpoint,
            rows,
            final_row_present,
            matches: checkpoint == expected && rows == expected && final_row_present,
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
        writer.connection.await?;
    }
    let expected: Vec<ClientReport> = reports
        .iter()
        .map(|report| ClientReport {
            owner: report.owner,
            attempted: report.attempted,
            acknowledged: report.acknowledged + 1,
            error: None,
            samples_ns: Vec::new(),
        })
        .collect();
    let (client, connection) = fixture.connect().await?;
    let result = progress(&client, &expected).await;
    drop(client);
    connection.await?;
    result
}
