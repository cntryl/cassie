//! Test-only held I/O on the real, published ordered-scratch filesystem.

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use cntryl_midge_core::failpoints::{fail, test_failpoint_guard, TestFailpointGuard};
use tokio::sync::oneshot;

use super::{CassieError, Midge};

mod filesystem;

pub use cntryl_midge_core::failpoints::worker_gate;

const HANG_GUARD: Duration = Duration::from_secs(30);
const CANCEL_REQUESTED: &str = "midge::ordered_scratch::cancel_requested";

/// The gate applies to one owner directory on this fixture's actual local filesystem.
#[derive(Clone, Default)]
pub struct ScratchIo(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    selected: Option<Selected>,
    counts: ScratchIoCounts,
}

/// Cumulative successful I/O on this fixture's native ordered run files.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ScratchIoCounts {
    pub reads: u64,
    pub read_bytes: u64,
    pub writes: u64,
    pub written_bytes: u64,
    pub nonsequential: u64,
}

struct Selected {
    directory: Option<PathBuf>,
    write: Option<WorkerBoundary>,
    unlink: Option<WorkerBoundary>,
}

struct WorkerBoundary {
    entered: oneshot::Sender<PathBuf>,
    release: mpsc::Receiver<()>,
}

struct TestBoundary {
    entered: oneshot::Receiver<PathBuf>,
    release: Option<mpsc::SyncSender<()>>,
}

impl TestBoundary {
    fn pair() -> (Self, WorkerBoundary) {
        let (entered, observed) = oneshot::channel();
        let (release, resume) = mpsc::sync_channel(1);
        (
            Self {
                entered: observed,
                release: Some(release),
            },
            WorkerBoundary {
                entered,
                release: resume,
            },
        )
    }

    async fn entered(&mut self) -> PathBuf {
        (&mut self.entered)
            .await
            .expect("selected native filesystem boundary")
    }

    fn release(&mut self) {
        self.release
            .take()
            .expect("one release")
            .send(())
            .expect("resume native scratch I/O");
    }
}

pub struct HeldScratchIo {
    fixture: ScratchIo,
    write: TestBoundary,
    unlink: TestBoundary,
}

impl ScratchIo {
    /// Returns and resets totals at an isolated statement boundary.
    ///
    /// # Panics
    /// Panics if another fixture operation poisoned the lock.
    #[must_use]
    pub fn take_counts(&self) -> ScratchIoCounts {
        std::mem::take(&mut self.0.lock().unwrap().counts)
    }

    /// Holds one completed physical scratch file write and that owner's directory unlink.
    ///
    /// # Panics
    /// Panics if this fixture already has an armed owner.
    #[must_use]
    pub fn arm(&self) -> HeldScratchIo {
        let (write, worker_write) = TestBoundary::pair();
        let (unlink, worker_unlink) = TestBoundary::pair();
        let previous = self.0.lock().unwrap().selected.replace(Selected {
            directory: None,
            write: Some(worker_write),
            unlink: Some(worker_unlink),
        });
        assert!(previous.is_none());
        HeldScratchIo {
            fixture: self.clone(),
            write,
            unlink,
        }
    }

    fn hold_write(&self, path: &Path) {
        let selected = self
            .0
            .lock()
            .unwrap()
            .selected
            .as_mut()
            .and_then(|selected| {
                let boundary = selected.write.take()?;
                selected.directory = path.parent().map(Path::to_path_buf);
                Some(boundary)
            });
        if let Some(selected) = selected {
            selected.hold(path);
        }
    }

    fn hold_unlink(&self, directory: &Path) {
        let selected = self
            .0
            .lock()
            .unwrap()
            .selected
            .as_mut()
            .and_then(|selected| {
                (selected.directory.as_deref() == Some(directory))
                    .then(|| selected.unlink.take())
                    .flatten()
            });
        if let Some(selected) = selected {
            selected.hold(directory);
        }
    }
}

impl WorkerBoundary {
    fn hold(self, path: &Path) {
        if self.entered.send(path.to_path_buf()).is_ok() {
            let _ = self.release.recv_timeout(HANG_GUARD);
        }
    }
}

impl HeldScratchIo {
    /// # Panics
    /// Panics if the expected persistent write cannot be observed.
    pub async fn write_started(&mut self) -> PathBuf {
        self.write.entered().await
    }

    /// # Panics
    /// Panics if the write gate has already closed.
    pub fn release_write(&mut self) {
        self.write.release();
    }

    /// # Panics
    /// Panics if the expected unlink cannot be observed.
    pub async fn unlink_started(&mut self) -> PathBuf {
        self.unlink.entered().await
    }

    /// # Panics
    /// Panics if the unlink gate has already closed.
    pub fn release_unlink(&mut self) {
        self.unlink.release();
    }
}

impl Drop for HeldScratchIo {
    fn drop(&mut self) {
        drop(self.fixture.0.lock().unwrap().selected.take());
    }
}

pub struct NativeCancelProbe {
    arrived: oneshot::Receiver<()>,
    _scenario: fail::FailScenario<'static>,
    _gate: TestFailpointGuard,
}

impl NativeCancelProbe {
    /// Observe the native flag store before the public cancel call waits for I/O.
    ///
    /// # Panics
    /// Panics if the published Midge callback cannot be configured.
    #[must_use]
    pub fn install() -> Self {
        let gate = test_failpoint_guard();
        let scenario = fail::FailScenario::setup();
        let (send, arrived) = oneshot::channel();
        let send = Mutex::new(Some(send));
        fail::cfg_callback(CANCEL_REQUESTED, move || {
            if let Some(send) = send.lock().unwrap().take() {
                let _ = send.send(());
            }
        })
        .expect("configure native cancel observation");
        Self {
            arrived,
            _scenario: scenario,
            _gate: gate,
        }
    }

    /// # Panics
    /// Panics if the native cancellation marker cannot be observed.
    pub async fn requested(&mut self) {
        (&mut self.arrived)
            .await
            .expect("ordered scratch cancel flag set");
    }
}

impl Midge {
    /// Opens a local Cassie adapter with the scratch I/O probe on real files.
    ///
    /// # Errors
    /// Returns the native filesystem, admission or opening error.
    #[doc(hidden)]
    pub fn new_local_with_held_scratch_io_for_test(
        directory: &Path,
        database: &str,
        limits: (Option<usize>, Option<usize>),
        io: ScratchIo,
    ) -> Result<Self, CassieError> {
        let root = filesystem::HeldScratchFs::new(directory, io)
            .map_err(|error| CassieError::from(error.into_midge()))?;
        let builder =
            cntryl_midge::OpenOptions::local(directory).filesystem_for_testing(Arc::new(root));
        let options = super::native_memory::build_options_with_limits(builder, limits.0, limits.1)?;
        Self::open_with_write_policy(
            options,
            database,
            super::storage_config::WritePolicy::Local,
            false,
        )
    }
}
