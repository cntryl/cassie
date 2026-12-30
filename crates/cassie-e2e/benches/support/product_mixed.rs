#[cfg(test)]
mod tests {
    #[test]
    fn should_choose_a_deterministic_product_smoke_profile() {
        use std::time::Duration;

        // Arrange
        let profile = Some("smoke");

        // Act
        let selected = super::profile_from(profile);

        // Assert
        assert_eq!(selected.name, "smoke");
        assert_eq!(selected.duration, Duration::from_secs(1));
    }

    #[test]
    fn should_calculate_percentile_from_individual_request_samples() {
        // Arrange
        let samples = [1_u64, 2, 3, 4];

        // Act
        let p95 = super::percentile(&samples, 95);

        // Assert
        assert_eq!(p95, 4);
    }

    #[test]
    fn should_count_arrivals_in_a_fixed_rate_window() {
        use std::time::Duration;

        // Arrange
        let cases = [
            (20, Duration::from_millis(100)),
            (2_000, Duration::from_secs(60)),
        ];

        // Act
        let scheduled = cases.map(|(rate, window)| super::scheduled_arrivals(rate, window));

        // Assert
        assert_eq!(scheduled, [2, 120_000]);
    }

    #[test]
    fn should_count_only_unacknowledged_arrivals_in_the_backlog() {
        // Arrange
        let cases = [(3, 2), (2, 3)];

        // Act
        let backlog = cases.map(|(arrivals, acknowledgements)| {
            super::backlog_at_window_end(arrivals, acknowledgements)
        });

        // Assert
        assert_eq!(backlog, [1, 0]);
    }
}

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use super::workloads::pgwire_listener::{PgwireClientConfig, PgwireListener};
use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie_runtime::CassieError;
use serde::Serialize;

pub struct PgwireFixture {
    server: PgwireListener,
    client_config: PgwireClientConfig,
}

impl PgwireFixture {
    /// Starts an authenticated PostgreSQL listener for the supplied benchmark database.
    ///
    /// # Errors
    ///
    /// Returns the listener bind, server startup, or initial handshake error.
    pub async fn start(
        cassie: Arc<Cassie>,
        config: &CassieRuntimeConfig,
    ) -> Result<Self, CassieError> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|error| {
                CassieError::Execution(format!("bind product pgwire listener: {error}"))
            })?;
        let (server, client, connection) = PgwireListener::start(listener, cassie, config).await?;
        drop(client);
        connection.await.map_err(|error| {
            CassieError::Execution(format!("product pgwire handshake task: {error}"))
        })?;
        let client_config = PgwireClientConfig::new(server.port(), config);
        Ok(Self {
            server,
            client_config,
        })
    }

    /// Opens reader connections and prepares the supplied statement on each one.
    ///
    /// # Panics
    ///
    /// Panics if configuration, connection, or statement preparation fails.
    pub async fn prepared_clients(
        &self,
        sql: &str,
        count: usize,
    ) -> Vec<(
        tokio_postgres::Client,
        tokio::task::JoinHandle<()>,
        tokio_postgres::Statement,
    )> {
        let mut clients = Vec::with_capacity(count);
        for _ in 0..count {
            let (client, connection) = self
                .client_config
                .connect()
                .await
                .expect("connect prepared pgwire reader");
            let statement = client.prepare(sql).await.expect("prepare pgwire reader");
            clients.push((client, connection, statement));
        }
        clients
    }

    /// Shuts down the listener and waits for the server task.
    ///
    /// # Panics
    ///
    /// Panics if the server fails or does not stop within the timeout.
    pub async fn shutdown(mut self) {
        self.server
            .shutdown()
            .await
            .expect("stop product pgwire listener");
    }
}

#[derive(Clone, Copy)]
pub struct ProductProfile {
    pub name: &'static str,
    pub duration: Duration,
    pub rate_scale: u64,
    pub seeded_rows: usize,
}

/// Selects the product benchmark profile from the environment.
///
/// # Panics
///
/// Panics when the profile is neither `smoke` nor `full`.
#[must_use]
pub fn profile() -> ProductProfile {
    profile_from(
        std::env::var("CASSIE_BENCH_PRODUCT_PROFILE")
            .ok()
            .as_deref(),
    )
}

fn profile_from(value: Option<&str>) -> ProductProfile {
    match value.unwrap_or("full") {
        "smoke" => ProductProfile {
            name: "smoke",
            duration: Duration::from_secs(1),
            rate_scale: 10,
            seeded_rows: 4_096,
        },
        "full" => ProductProfile {
            name: "full",
            duration: Duration::from_secs(60),
            rate_scale: 1,
            seeded_rows: 100_000,
        },
        other => panic!("unsupported CASSIE_BENCH_PRODUCT_PROFILE '{other}'"),
    }
}

/// Creates the configured directory for product benchmark reports.
///
/// # Panics
///
/// Panics if the output directory is absent from the environment or cannot be created.
pub fn output_dir() -> PathBuf {
    let path = std::env::var_os("CASSIE_BENCH_PRODUCT_OUTPUT_DIR")
        .map(PathBuf::from)
        .expect("set CASSIE_BENCH_PRODUCT_OUTPUT_DIR");
    std::fs::create_dir_all(&path).expect("create product benchmark output directory");
    path
}

/// Writes and atomically publishes a product benchmark report.
///
/// # Panics
///
/// Panics if the report cannot be serialized, written, or published.
pub fn write_json(directory: &Path, name: &str, value: &impl Serialize) -> PathBuf {
    let path = directory.join(name);
    let temporary = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(value).expect("serialize product benchmark evidence");
    std::fs::write(&temporary, bytes).expect("write product benchmark evidence");
    std::fs::rename(&temporary, &path).expect("publish product benchmark evidence");
    path
}

#[derive(Clone, Debug, Serialize)]
pub struct FixedRateReport {
    pub scheduled: u64,
    pub offered: u64,
    pub acknowledged: u64,
    pub acknowledged_at_window_end: u64,
    pub backlog_at_window_end: u64,
    pub generator_late: u64,
    pub acknowledged_after_window: u64,
    pub elapsed_millis: u128,
    pub drain_millis: u128,
    pub raw_latency_us: Vec<u64>,
}

/// Runs and drains the scheduled writes while recording the measurement boundary.
///
/// # Panics
///
/// Panics if the rate is zero, a write fails, the producer stops unexpectedly,
/// or a queued write is lost.
pub fn run_fixed_rate(
    rate_per_second: u64,
    duration: Duration,
    mut write: impl FnMut(u64) -> Result<(), String>,
) -> FixedRateReport {
    enum Message {
        Work(u64),
        Boundary {
            scheduled: u64,
            offered: u64,
            acknowledged: u64,
        },
    }
    assert!(rate_per_second > 0, "fixed rate must be positive");
    let (sender, receiver) = mpsc::channel();
    let acknowledged = Arc::new(AtomicU64::new(0));
    let producer_acknowledged = Arc::clone(&acknowledged);
    let producer_start = Instant::now();
    let producer = thread::spawn(move || {
        let window_end = producer_start + duration;
        let scheduled = scheduled_arrivals(rate_per_second, duration);
        let mut offered = 0_u64;
        for sequence in 0..scheduled {
            let deadline = producer_start
                + Duration::from_nanos(sequence.saturating_mul(1_000_000_000) / rate_per_second);
            if let Some(wait) = deadline.checked_duration_since(Instant::now()) {
                thread::sleep(wait);
            }
            if Instant::now() >= window_end {
                break;
            }
            sender
                .send(Message::Work(sequence))
                .expect("workload writer remains active");
            offered = offered.saturating_add(1);
        }
        if let Some(wait) = window_end.checked_duration_since(Instant::now()) {
            thread::sleep(wait);
        }
        sender
            .send(Message::Boundary {
                scheduled,
                offered,
                acknowledged: producer_acknowledged.load(Ordering::Acquire),
            })
            .expect("workload writer records the measurement boundary");
        (scheduled, offered)
    });

    let mut offered_at_window_end = 0_u64;
    let mut acknowledged_at_window_end = 0_u64;
    let mut scheduled_at_window_end = 0_u64;
    let mut raw_latency_us = Vec::new();
    let window_end = producer_start + duration;
    let mut consumed = 0_u64;
    for message in receiver {
        match message {
            Message::Work(sequence) => {
                consumed = consumed.saturating_add(1);
                let started = Instant::now();
                write(sequence).unwrap_or_else(|error| panic!("fixed-rate write failed: {error}"));
                let elapsed = started.elapsed();
                raw_latency_us.push(u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX));
                acknowledged.fetch_add(1, Ordering::Release);
            }
            Message::Boundary {
                scheduled,
                offered,
                acknowledged,
            } => {
                scheduled_at_window_end = scheduled;
                offered_at_window_end = offered;
                acknowledged_at_window_end = acknowledged;
            }
        }
    }
    let (scheduled, offered) = producer.join().expect("fixed-rate producer completed");
    let acknowledged = acknowledged.load(Ordering::Acquire);
    assert_eq!(consumed, offered, "every offered workload item is consumed");
    let acknowledged_after_window = acknowledged.saturating_sub(acknowledged_at_window_end);
    let elapsed_millis = duration.as_millis();
    let drain_millis = Instant::now()
        .saturating_duration_since(window_end)
        .as_millis();
    FixedRateReport {
        scheduled,
        offered,
        acknowledged,
        acknowledged_at_window_end,
        backlog_at_window_end: backlog_at_window_end(
            scheduled_at_window_end,
            acknowledged_at_window_end,
        ),
        generator_late: scheduled.saturating_sub(offered_at_window_end),
        acknowledged_after_window,
        elapsed_millis,
        drain_millis,
        raw_latency_us,
    }
}

fn scheduled_arrivals(rate_per_second: u64, duration: Duration) -> u64 {
    let scheduled = duration
        .as_nanos()
        .saturating_mul(u128::from(rate_per_second))
        .div_ceil(1_000_000_000);
    u64::try_from(scheduled).unwrap_or(u64::MAX)
}

fn backlog_at_window_end(scheduled: u64, acknowledged: u64) -> u64 {
    scheduled.saturating_sub(acknowledged)
}

/// Returns the nearest-rank latency percentile in microseconds.
#[must_use]
pub fn percentile(samples: &[u64], percentile: usize) -> u64 {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    sorted
        .get(
            sorted
                .len()
                .saturating_mul(percentile)
                .div_ceil(100)
                .saturating_sub(1),
        )
        .copied()
        .unwrap_or_default()
}
