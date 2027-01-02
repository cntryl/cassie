//! A real process interruption leaves runs for the next fenced Cassie open.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use cntryl_midge::{MidgeError, OpenOptions, WriterHandoffConfig};
use serde_json::json;

use super::{
    durable_state, seed_durable_row, stage_one_large_run, Midge, ScratchDirectory, WritePolicy,
    HANG_GUARD, LOCAL_DISK_BYTES, SORT_LIMITS,
};
use crate::adapter::CassieError;

const CHILD_DB: &str = "CASSIE_ORDERED_SCRATCH_TEST_CHILD_DB";
const CHILD_READY: &str = "CASSIE_ORDERED_SCRATCH_TEST_CHILD_READY";
const TEST: &str = "adapter::ordered_scratch_tests::interruption::should_remove_orphaned_scratch_during_fenced_reopen";
const SOURCE: &str = "interrupted_scratch_source";
const ROW_ID: &str = "acknowledged";
const INTERRUPTION_SIGNAL: [u8; 1] = *b"!";
const INTERRUPTION_EXIT: i32 = 86;

#[test]
fn should_remove_orphaned_scratch_during_fenced_reopen() {
    if let Some(path) = std::env::var_os(CHILD_DB) {
        let ready = std::env::var_os(CHILD_READY).expect("parent ready path");
        interrupt_child(Path::new(&path), Path::new(&ready));
    }

    // Arrange
    let directory = ScratchDirectory::new();
    let control = ScratchDirectory::new();
    let ready = control.0.join("ready");
    let mut child = OwnedChild(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--test-threads=1"])
            .env(CHILD_DB, &directory.0)
            .env(CHILD_READY, &ready)
            .stdin(Stdio::piped())
            .spawn()
            .expect("start the isolated scratch writer"),
    );
    let seed_sequence = wait_until(
        "child scratch writer did not become ready",
        || match fs::read(&ready) {
            Ok(bytes) => Some(u64::from_be_bytes(
                bytes.try_into().expect("ready sequence"),
            )),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                assert!(
                    child.0.try_wait().unwrap().is_none(),
                    "child exited before producing scratch"
                );
                None
            }
            Err(error) => panic!("read child readiness: {error}"),
        },
    );
    let live_runs = directory.live_run_bytes();
    let live_lease = open_generation(&directory.0, 2)
        .err()
        .expect("the child's lease must reject another writer");
    assert!(
        matches!(live_lease, CassieError::Native(MidgeError::LeaseHeld(_))),
        "{live_lease}"
    );
    assert_eq!(directory.live_run_bytes(), live_runs);

    // Act
    child
        .0
        .stdin
        .as_mut()
        .expect("child interruption pipe")
        .write_all(&INTERRUPTION_SIGNAL)
        .expect("interrupt the ready child");
    let status = wait_until("scratch writer did not exit", || {
        child.0.try_wait().unwrap()
    });
    let orphaned = directory.live_run_bytes();
    let mut reopened =
        wait_until(
            "interrupted writer's lease did not expire",
            || match open_generation(&directory.0, 2) {
                Ok(store) => Some(store),
                Err(CassieError::Native(MidgeError::LeaseHeld(_))) => None,
                Err(error) => panic!("fenced reopen failed: {error}"),
            },
        );
    let after_reopen = directory.live_run_bytes();
    let lease_healthy = reopened.engine.is_primary_lease_healthy();
    reopened
        .ensure_families_ready()
        .expect("recover Cassie storage");
    let rows = reopened.scan_documents(SOURCE).unwrap();
    let recovered_sequence = durable_state(&reopened).0.current_sequence;
    reopened
        .engine
        .shutdown(HANG_GUARD)
        .expect("stop recovered storage");

    // Assert
    assert_eq!(status.code(), Some(INTERRUPTION_EXIT));
    assert_eq!(live_runs.len(), 1);
    assert!(live_runs.values().all(|bytes| *bytes > 0));
    assert_eq!(orphaned, live_runs);
    assert_eq!(after_reopen, BTreeMap::new());
    assert!(lease_healthy);
    assert!(seed_sequence > 0 && recovered_sequence >= seed_sequence);
    let [row] = rows.as_slice() else {
        panic!("expected one recovered Cassie row, got {}", rows.len());
    };
    assert_eq!(row.id, ROW_ID);
    assert_eq!(
        row.payload,
        json!({"value": "survives process interruption"})
    );
}

fn open_generation(path: &Path, generation: u64) -> Result<Midge, CassieError> {
    let options = OpenOptions::local(path)
        .local_storage_budget(LOCAL_DISK_BYTES)
        .lease_ttl(Duration::from_secs(2))
        .lease_clock_skew_tolerance_for_testing(Duration::ZERO)
        .open_timeout(Duration::from_secs(5))
        .writer_handoff(WriterHandoffConfig::new(generation))
        .build()?;
    // Exercise Midge's native generation-aware lease acquisition and expiry.
    // Cassie's optional live-replacement negotiation would wait on the old process.
    Midge::open_with_write_policy(options, "postgres", WritePolicy::Local, false)
}

fn interrupt_child(path: &Path, ready: &Path) -> ! {
    let store = open_generation(path, 1).expect("open first native writer generation");
    store
        .ensure_families_ready()
        .expect("bootstrap Cassie storage");
    seed_durable_row(
        &store,
        SOURCE,
        ROW_ID,
        json!({"value": "survives process interruption"}),
    );
    let mut writer = store.engine.open_ordered_scratch(SORT_LIMITS).unwrap();
    stage_one_large_run(&mut writer);
    let (frontiers, appends) = durable_state(&store);
    assert!(store.engine.is_primary_lease_healthy());
    assert!(appends > 0 && frontiers.wal_local_durable_seq >= frontiers.current_sequence);

    let ready_staging = ready.with_extension("staged");
    fs::write(&ready_staging, frontiers.current_sequence.to_be_bytes()).unwrap();
    fs::rename(ready_staging, ready).expect("publish readiness after the physical run exists");
    let mut signal = [0];
    std::io::stdin()
        .read_exact(&mut signal)
        .expect("wait for the parent's interruption signal");
    assert_eq!(signal, INTERRUPTION_SIGNAL);
    // Exit with the scratch writer and storage handles alive. No Rust destructor runs.
    std::process::exit(INTERRUPTION_EXIT);
}

fn wait_until<T>(failure: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + HANG_GUARD;
    loop {
        if let Some(observed) = probe() {
            return observed;
        }
        assert!(Instant::now() < deadline, "{failure}");
        std::thread::park_timeout(Duration::from_millis(10));
    }
}

struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}
