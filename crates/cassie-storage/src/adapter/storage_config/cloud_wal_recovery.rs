use std::num::NonZeroUsize;

use cntryl_midge::{MemoryBudget, OpenOptionsBuilder};

use super::{
    optional_env_value, storage_mode_from, unsupported, CassieError, OpenOptions, WritePolicy,
};
use crate::adapter::native_memory::{
    build_cloud_options_with_flush_cap, build_options_with_limits,
};

const ENV_CLOUD_WAL_RECOVERY_MEMORY: &str = "CASSIE_STORAGE_CLOUD_WAL_RECOVERY_MEMORY_BUDGET_BYTES";
const ENV_RUNTIME_MEMORY: &str = "CASSIE_STORAGE_MEMORY_BUDGET_BYTES";

pub(super) fn build_options(
    mut builder: OpenOptionsBuilder,
    policy: WritePolicy,
    runtime: Option<usize>,
    memtable: Option<usize>,
    recovery: Option<usize>,
    flush_cap: Option<NonZeroUsize>,
) -> Result<OpenOptions, CassieError> {
    if let Some(bytes) = recovery {
        // Midge validates the mode, minimum recovery size and native pools.
        builder = builder.cloud_wal_recovery_memory_budget(bytes);
    }
    if policy != WritePolicy::CloudBackground {
        return build_options_with_limits(builder, runtime, memtable);
    }

    // The explicit replay allowance opts in to a separate cloud runtime
    // pool. The memtable override remains specific to memory and local mode.
    if recovery.is_none() {
        return build_cloud_options_with_flush_cap(builder, flush_cap);
    }
    if let Some(bytes) = runtime {
        builder = builder.memory_budget(MemoryBudget::Bytes(bytes));
    }
    build_cloud_options_with_flush_cap(builder, flush_cap)
}

pub(super) fn environment_limits(
    read_env: &impl Fn(&str) -> Option<String>,
    runtime: Option<usize>,
) -> Result<(Option<usize>, Option<usize>), CassieError> {
    let recovery = environment_bytes(read_env, ENV_CLOUD_WAL_RECOVERY_MEMORY)?;
    let runtime =
        if runtime.is_none() && recovery.is_some() && storage_mode_from(read_env) == "cloud" {
            environment_bytes(read_env, ENV_RUNTIME_MEMORY)?
        } else {
            runtime
        };
    Ok((runtime, recovery))
}

fn environment_bytes(
    read_env: &impl Fn(&str) -> Option<String>,
    key: &str,
) -> Result<Option<usize>, CassieError> {
    optional_env_value(read_env, key)?
        .map(|value| {
            value
                .parse::<NonZeroUsize>()
                .map(NonZeroUsize::get)
                .map_err(|_| unsupported(format!("{key} must be a positive byte count")))
        })
        .transpose()
}
