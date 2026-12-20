use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use crate::types::Value;
use cassie_storage::adapter::documents::copy_retry_test_hooks::{self, Boundary};
use cassie_storage::adapter::{
    inject_native_commit_unknown_before_commit, set_document_write_storage_failures,
    DocumentWriteStorageFailure,
};

use super::{
    assert_connection_reusable, assert_idle, mpsc, oneshot, run_test, Arc, Cassie, Client,
    Duration, HashMap, Mutex, OnceLock, Pause, WireHarness, WorkerBoundary,
};

const COPY: &[u8] = b"COPY wire_commit_rows FROM STDIN WITH (FORMAT CSV)\0";
const PRESSURE_DETAIL: &[u8] =
    b"DStorage write pressure exhausted the COPY deadline. This batch was not applied; retry after write pressure clears.";

#[derive(Clone, Copy)]
enum Failure {
    Stall,
    Fenced,
    Unknown,
}

struct Wait {
    deadline: Option<Instant>,
    timeout: Duration,
}

struct WorkerProbe {
    failure: Failure,
    attempts: Arc<AtomicUsize>,
    wait: Option<oneshot::Sender<Wait>>,
    resume: mpsc::Receiver<()>,
}

struct Probe {
    key: usize,
    attempts: Arc<AtomicUsize>,
    wait: oneshot::Receiver<Wait>,
    resume: mpsc::SyncSender<()>,
}

fn probes() -> &'static Mutex<HashMap<usize, WorkerProbe>> {
    static PROBES: OnceLock<Mutex<HashMap<usize, WorkerProbe>>> = OnceLock::new();
    PROBES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn key(cassie: &Cassie) -> usize {
    Arc::as_ptr(&cassie.midge) as usize
}

impl Probe {
    fn install(cassie: &Cassie, failure: Failure) -> Self {
        let key = key(cassie);
        let attempts = Arc::new(AtomicUsize::new(0));
        let (waiter, wait) = oneshot::channel();
        let (resume, resumed) = mpsc::sync_channel(1);
        let replaced = probes().lock().unwrap().insert(
            key,
            WorkerProbe {
                failure,
                attempts: Arc::clone(&attempts),
                wait: Some(waiter),
                resume: resumed,
            },
        );
        assert!(replaced.is_none());
        Self {
            key,
            attempts,
            wait,
            resume,
        }
    }

    async fn after_wait(&mut self) -> Wait {
        (&mut self.wait)
            .await
            .expect("the actual native pressure wait returned")
    }

    fn release(&self) {
        self.resume.send(()).expect("release the COPY worker");
    }

    fn attempts(&self) -> usize {
        self.attempts.load(Ordering::Relaxed)
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        probes().lock().unwrap().remove(&self.key);
    }
}

pub(in crate::pgwire::connection) struct WorkerGuard {
    _observation: copy_retry_test_hooks::Guard,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        set_document_write_storage_failures(DocumentWriteStorageFailure::WriteStall, 0);
    }
}

pub(in crate::pgwire::connection) fn install_on_worker(cassie: &Cassie) -> Option<WorkerGuard> {
    let mut probe = probes().lock().unwrap().remove(&key(cassie))?;
    let observation = copy_retry_test_hooks::observe(move |event| match event {
        Boundary::Attempt => {
            if probe.attempts.fetch_add(1, Ordering::Relaxed) == 0 {
                match probe.failure {
                    Failure::Stall => {
                        set_document_write_storage_failures(
                            DocumentWriteStorageFailure::WriteStall,
                            1,
                        );
                    }
                    Failure::Fenced => {
                        set_document_write_storage_failures(DocumentWriteStorageFailure::Fenced, 1);
                    }
                    Failure::Unknown => inject_native_commit_unknown_before_commit(),
                }
            }
        }
        Boundary::AfterWait { deadline, timeout } => {
            if let Some(wait) = probe.wait.take() {
                if wait.send(Wait { deadline, timeout }).is_ok() {
                    let _ = probe.resume.recv_timeout(Duration::from_secs(10));
                }
            }
        }
    });
    Some(WorkerGuard {
        _observation: observation,
    })
}

async fn start_copy(client: &mut Client, payload: &[u8]) {
    client.simple(COPY).await;
    assert_eq!(client.read_frame().await.0, b'G');
    client.send(b'd', payload).await;
    client.send(b'c', &[]).await;
}

fn assert_copied(messages: &[(u8, Vec<u8>)], expected: &[u8]) {
    assert_idle(messages);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].0, b'C');
    assert_eq!(messages[0].1, expected);
}

fn error_fields(messages: &[(u8, Vec<u8>)]) -> Vec<&[u8]> {
    assert_idle(messages);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].0, b'E');
    messages[0].1.split(|byte| *byte == 0).collect()
}

async fn seed_committed_copy(client: &mut Client) {
    start_copy(client, b"1\n").await;
    assert_copied(&client.through_ready().await, b"COPY 1\0");
}

fn assert_rows(harness: &WireHarness, expected: &[i64]) {
    let result = harness
        .query("SELECT id FROM wire_commit_rows ORDER BY id")
        .unwrap();
    let rows = expected
        .iter()
        .map(|value| [Value::Int64(*value)])
        .collect::<Vec<_>>();
    assert_eq!(result.rows(), rows.as_slice());
}

#[test]
fn should_report_unapplied_copy_when_native_pressure_exhausts_the_deadline() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        seed_committed_copy(&mut client).await;
        client.simple(b"SET statement_timeout = '2s'\0").await;
        assert_eq!(client.through_ready().await[0].0, b'C');
        let mut probe = Probe::install(&harness.cassie, Failure::Stall);

        // Act
        start_copy(&mut client, b"2\n3\n").await;
        let waited = probe.after_wait().await;
        tokio::time::sleep_until(waited.deadline.expect("session COPY deadline").into()).await;
        probe.release();
        let messages = client.through_ready().await;

        // Assert
        let fields = error_fields(&messages);
        assert!(fields.contains(&&b"C57014"[..]));
        assert!(fields.contains(&&b"Mquery timeout exceeded"[..]));
        assert!(fields.contains(&PRESSURE_DETAIL));
        assert_eq!(probe.attempts(), 1);
        assert!(waited.timeout <= Duration::from_millis(100));
        assert_rows(&harness, &[1]);
        assert_connection_reusable(&mut client).await;
        harness.stop().await;
    });
}

#[test]
fn should_preserve_explicit_cancel_after_the_copy_pressure_wait() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        seed_committed_copy(&mut client).await;
        let mut probe = Probe::install(&harness.cassie, Failure::Stall);

        // Act
        start_copy(&mut client, b"2\n3\n").await;
        probe.after_wait().await;
        client.cancel(harness.address).await;
        probe.release();
        let messages = client.through_ready().await;

        // Assert
        let fields = error_fields(&messages);
        assert!(fields.contains(&&b"C57014"[..]));
        assert!(fields.contains(&&b"Mquery canceled"[..]));
        assert!(!fields.iter().any(|field| field.starts_with(b"D")));
        assert_eq!(probe.attempts(), 1);
        assert_rows(&harness, &[1]);
        assert_connection_reusable(&mut client).await;
        harness.stop().await;
    });
}

#[test]
fn should_apply_copy_once_after_native_write_pressure_clears() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        seed_committed_copy(&mut client).await;
        let generation = harness
            .cassie
            .midge
            .collection_generation("wire_commit_rows")
            .unwrap();
        let mut probe = Probe::install(&harness.cassie, Failure::Stall);

        // Act
        start_copy(&mut client, b"2\n3\n").await;
        probe.after_wait().await;
        probe.release();
        let messages = client.through_ready().await;

        // Assert
        assert_copied(&messages, b"COPY 2\0");
        assert_eq!(probe.attempts(), 2);
        assert_eq!(
            harness
                .cassie
                .midge
                .collection_generation("wire_commit_rows")
                .unwrap(),
            generation + 1
        );
        assert_rows(&harness, &[1, 2, 3]);
        harness.stop().await;
    });
}

#[test]
fn should_return_a_fenced_copy_without_retrying() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        seed_committed_copy(&mut client).await;
        let probe = Probe::install(&harness.cassie, Failure::Fenced);

        // Act
        start_copy(&mut client, b"2\n3\n").await;
        let messages = client.through_ready().await;

        // Assert
        let fields = error_fields(&messages);
        assert!(fields.contains(&&b"C57P03"[..]));
        assert!(fields
            .iter()
            .any(|field| field.starts_with(b"Mtemporary storage unavailable: midge fenced:")));
        assert_eq!(probe.attempts(), 1);
        assert_rows(&harness, &[1]);
        harness.stop().await;
    });
}

#[test]
fn should_preserve_an_unknown_copy_outcome_without_retrying() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        seed_committed_copy(&mut client).await;
        let probe = Probe::install(&harness.cassie, Failure::Unknown);

        // Act
        start_copy(&mut client, b"2\n3\n").await;
        let messages = client.through_ready().await;

        // Assert
        let fields = error_fields(&messages);
        assert!(fields.contains(&&b"C58030"[..]));
        assert!(fields
            .iter()
            .any(|field| field.starts_with(b"Mstorage error: midge write outcome unknown:")));
        assert_eq!(probe.attempts(), 1);
        assert!(harness.cassie.check_storage_recovery_required().is_err());
        harness.stop().await;
    });
}

#[test]
fn should_acknowledge_a_published_copy_given_late_cancellation() {
    run_test(async {
        // Arrange
        let (harness, mut client) = WireHarness::bind(2).await;
        seed_committed_copy(&mut client).await;
        let mut probe = Probe::install(&harness.cassie, Failure::Stall);
        let mut after = Pause::install(
            &harness.cassie,
            "pgwire_copy_from_stdin",
            WorkerBoundary::After,
        );

        // Act
        start_copy(&mut client, b"2\n3\n").await;
        probe.after_wait().await;
        probe.release();
        after.wait().await;
        client.cancel(harness.address).await;
        after.release();
        let messages = client.through_ready().await;

        // Assert
        assert_copied(&messages, b"COPY 2\0");
        assert_eq!(probe.attempts(), 2);
        assert_rows(&harness, &[1, 2, 3]);
        harness.stop().await;
    });
}
