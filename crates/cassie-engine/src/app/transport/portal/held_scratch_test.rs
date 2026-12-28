//! Test-only construction of the real filesystem probe instance.

use std::path::Path;
use std::sync::Arc;

use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;
use cassie_runtime::CassieError;
use cassie_storage::adapter::Midge;

pub use cassie_storage::adapter::scratch_io_test::{
    worker_gate, NativeCancelProbe, ScratchIo, ScratchIoCounts,
};

/// Opens the isolated local test storage with a held native scratch file write.
///
/// # Errors
/// Returns runtime or native storage configuration errors.
pub fn open_local(
    directory: &Path,
    config: CassieRuntimeConfig,
    io: ScratchIo,
) -> Result<Cassie, CassieError> {
    config.limits.validate_admission_limits()?;
    let storage = Midge::new_local_with_held_scratch_io_for_test(
        directory,
        &config.database,
        (
            config.storage_memory_budget_bytes,
            config.storage_memtable_size_bytes,
        ),
        io,
    )?;
    Cassie::new_with_midge_and_config(Arc::new(storage), config)
}
