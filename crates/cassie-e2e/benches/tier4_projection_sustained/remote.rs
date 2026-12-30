use std::io::{self, BufReader};
use std::net::SocketAddr;
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::json;

use super::{client::ClientReport, fixture::Fixture, verification};

pub struct Remote {
    pub address: SocketAddr,
    pub source: String,
    pub verify_from: Option<PathBuf>,
}

#[derive(Deserialize)]
struct LiveEvidence {
    record: String,
    source: String,
    server_source: String,
    clients: usize,
    valid: bool,
    client_reports: Vec<ClientReport>,
}

impl Remote {
    pub fn load() -> Result<Option<Self>, Box<dyn std::error::Error>> {
        let verify_from = std::env::var_os("CASSIE_SUSTAINED_VERIFY_FROM").map(PathBuf::from);
        let Ok(address) = std::env::var("CASSIE_SUSTAINED_REMOTE") else {
            if verify_from.is_some() {
                return Err(
                    io::Error::other("reopen verification requires a remote address").into(),
                );
            }
            return Ok(None);
        };
        Ok(Some(Self {
            address: address.parse()?,
            source: std::env::var("CASSIE_SUSTAINED_SERVER_SOURCE")?,
            verify_from,
        }))
    }

    pub async fn verify_reopen(
        &self,
        source: &str,
        clients: usize,
        path: &std::path::Path,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let report: LiveEvidence =
            serde_json::from_reader(BufReader::new(std::fs::File::open(path)?))?;
        if report.record != "verification"
            || report.source != source
            || report.server_source != self.source
            || report.clients != clients
            || !report.valid
            || report.client_reports.len() != clients
            || !report
                .client_reports
                .iter()
                .enumerate()
                .all(|(index, item)| {
                    i64::try_from(index) == Ok(item.owner)
                        && item.attempted == item.acknowledged
                        && item.error.is_none()
                })
        {
            return Err(
                io::Error::other("live sustained evidence does not match the reopen run").into(),
            );
        }
        let recovery =
            verification::recover(Fixture::remote(self.address), &report.client_reports, true)
                .await?;
        let valid = recovery.valid();
        println!(
            "{}",
            json!({
                "record": "reopened_verification", "source": source, "server_source": self.source,
                "target": self.address.to_string(), "clients": clients, "valid": valid,
                "recovered_progress": recovery.progress, "replayed_next_event": recovery.replayed
            })
        );
        if !valid {
            return Err(io::Error::other("sustained projection reopen verification failed").into());
        }
        Ok(())
    }
}
