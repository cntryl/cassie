use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cassie::app::Cassie;
use cassie_runtime::CassieError;
use cassie_storage::adapter::Midge;

use super::workloads::BenchContext;

pub(super) struct OwnedBenchmarkStorage {
    path: Option<PathBuf>,
    context: Option<BenchContext>,
    native: Option<Arc<Midge>>,
}

impl OwnedBenchmarkStorage {
    pub(super) fn prepare(
        path: PathBuf,
        build: impl FnOnce(PathBuf, &mut dyn FnMut(&Cassie)) -> Result<BenchContext, CassieError>,
    ) -> Result<Self, CassieError> {
        let mut storage = Self {
            path: Some(path.clone()),
            context: None,
            native: None,
        };
        // Keep native storage reachable if startup, seeding, or indexing fails.
        let context = build(path, &mut |cassie| {
            storage.native = Some(Arc::clone(&cassie.midge));
        })?;
        storage.context = Some(context);
        Ok(storage)
    }

    pub(super) fn context(&self) -> &BenchContext {
        self.context.as_ref().expect("prepared benchmark storage")
    }

    pub(super) fn close(&mut self) -> Result<(), CassieError> {
        let Some(path) = self.path.take() else {
            return Ok(());
        };
        if let Some(context) = self.context.take() {
            context.cassie.shutdown();
            drop(context);
        }
        let (removal, phase) = if let Some(storage) = self.native.take() {
            storage
                .shutdown_owned_for_test(Duration::from_secs(5))
                .map_err(|error| {
                    CassieError::Execution(format!(
                        "could not shut down native benchmark storage at {} ({error})",
                        path.display()
                    ))
                })?;
            (std::fs::remove_dir_all(&path), "after native shutdown")
        } else {
            // A constructor error can leave native files before the observer runs.
            (
                std::fs::remove_dir(&path),
                "before observing native storage",
            )
        };
        match removal {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(CassieError::Execution(format!(
                "retained benchmark directory {} {phase} ({error})",
                path.display()
            ))),
        }
    }
}

impl Drop for OwnedBenchmarkStorage {
    fn drop(&mut self) {
        if let Err(error) = self.close() {
            tracing::warn!(%error, "Benchmark fixture storage cleanup failed");
        }
    }
}
