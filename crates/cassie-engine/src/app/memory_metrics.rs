//! The memory of the process and of the storage engine for `/metrics` (#1652).

use std::time::Duration;

use super::Cassie;

/// How long `/metrics` waits for the storage engine, which can be busy.
const NATIVE_TIMEOUT: Duration = Duration::from_millis(500);

impl Cassie {
    /// `process` is what the operating system counts, `storage` what the
    /// storage engine reserved. Either is `null` where it cannot be read.
    pub(super) fn memory_metrics(&self) -> serde_json::Value {
        let native = self
            .midge
            .native_memory_diagnostics_within(NATIVE_TIMEOUT)
            .ok();
        serde_json::json!({
            "process": std::fs::read_to_string("/proc/self/status")
                .ok()
                .as_deref()
                .and_then(process_memory),
            "storage": native.map(|native| serde_json::json!({
                "budget": native.runtime.memory_budget,
                "memtable_bytes": native.runtime.total_memtable_bytes,
                "retired_memtable_bytes": native.runtime.retired_memtable_bytes,
                "memtable_limit_bytes": native.runtime.effective_memtable_limit,
                "write_stalled": native.runtime.write_stalled,
            })),
        })
    }
}

/// Reads the resident memory from the text of `/proc/self/status`.
fn process_memory(status: &str) -> Option<serde_json::Value> {
    let bytes = |name: &str| {
        let line = status
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?;
        let kibibytes = line.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()?;
        kibibytes.checked_mul(1024)
    };
    Some(serde_json::json!({
        "resident_bytes": bytes("VmRSS")?,
        "peak_resident_bytes": bytes("VmHWM")?,
        "anonymous_bytes": bytes("RssAnon")?,
        "file_bytes": bytes("RssFile")?,
    }))
}

#[cfg(test)]
mod tests {
    use super::process_memory;
    use crate::app::Cassie;

    /// Refs #1652.
    #[test]
    fn should_read_the_resident_memory_of_the_process() {
        // Arrange
        let status = "Name:\tcassie\nVmHWM:\t  200 kB\nVmRSS:\t  120 kB\nRssAnon:\t  100 kB\n\
                      RssFile:\t   20 kB\nThreads:\t4\n";

        // Act
        let memory = process_memory(status);
        let without_values = process_memory("Name:\tcassie\n");

        // Assert
        assert_eq!(
            memory,
            Some(serde_json::json!({
                "resident_bytes": 122_880,
                "peak_resident_bytes": 204_800,
                "anonymous_bytes": 102_400,
                "file_bytes": 20_480,
            }))
        );
        assert_eq!(without_values, None);
    }

    /// Refs #1652.
    #[test]
    fn should_report_the_memory_budget_of_the_storage_engine() {
        // Arrange
        let cassie =
            Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
                .expect("open Cassie");
        cassie.startup().expect("start Cassie");

        // Act
        let storage = cassie.metrics()["memory"]["storage"].clone();

        // Assert
        let limit = storage["budget"]["limit_bytes"].as_u64();
        let used = storage["budget"]["used_bytes"].as_u64();
        assert!(limit > Some(0), "{storage}");
        assert!(used <= limit, "{storage}");
        assert!(storage["memtable_bytes"].is_u64(), "{storage}");
    }
}
