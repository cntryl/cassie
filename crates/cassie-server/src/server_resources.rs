use cassie::{CassieError, CassieRuntimeConfig};
use std::path::Path;

fn apply_container_limits(
    _config: &mut CassieRuntimeConfig,
    _memory_limit: Option<usize>,
    _parallelism: usize,
) -> Result<(), CassieError> {
    Ok(())
}

fn cgroup_memory_limit_from(_read: impl Fn(&Path) -> Option<String>) -> Option<usize> {
    None
}

#[cfg(test)]
mod tests {
    use super::{apply_container_limits, cgroup_memory_limit_from, CassieRuntimeConfig, Path};
    use std::collections::BTreeMap;

    const MIB: usize = 1024 * 1024;
    const MOUNT: &str = "12 3 0:100 /service /sys/fs/cgroup ro,nosuid - cgroup2 cgroup rw\n";

    fn cgroup_limit(membership: &str, limits: &[(&str, &str)]) -> Option<usize> {
        let mut files = BTreeMap::from([
            ("/proc/self/cgroup", membership),
            ("/proc/self/mountinfo", MOUNT),
        ]);
        files.extend(limits.iter().copied());
        cgroup_memory_limit_from(|path: &Path| files.get(path.to_str()?).map(ToString::to_string))
    }

    #[test]
    fn should_select_the_smallest_finite_cgroup_ancestor_limit() {
        // Arrange
        let limits = [
            ("/sys/fs/cgroup/memory.max", "max\n"),
            ("/sys/fs/cgroup/team/memory.max", "536870912\n"),
            ("/sys/fs/cgroup/team/worker/memory.max", "805306368\n"),
        ];

        // Act
        let detected = cgroup_limit("0::/service/team/worker\n", &limits);

        // Assert
        assert_eq!(detected, Some(512 * MIB));
    }

    #[test]
    fn should_leave_an_unbounded_cgroup_without_a_detected_limit() {
        // Arrange
        let limits = [("/sys/fs/cgroup/memory.max", "max\n")];

        // Act
        let detected = cgroup_limit("0::/service\n", &limits);

        // Assert
        assert_eq!(detected, None);
    }

    #[test]
    fn should_ignore_an_unmapped_cgroup_mount() {
        // Arrange
        let limits = [("/sys/fs/cgroup/memory.max", "536870912")];

        // Act
        let detected = cgroup_limit("0::/unrelated\n", &limits);

        // Assert
        assert_eq!(detected, None);
    }

    #[test]
    fn should_decline_a_malformed_cgroup_limit() {
        // Arrange
        let limits = [
            ("/sys/fs/cgroup/memory.max", "536870912"),
            ("/sys/fs/cgroup/team/memory.max", "not-a-quota"),
        ];

        // Act
        let detected = cgroup_limit("0::/service/team\n", &limits);

        // Assert
        assert_eq!(detected, None);
    }

    #[test]
    fn should_leave_a_missing_cgroup_without_a_detected_limit() {
        // Arrange
        let limits = [];

        // Act
        let detected = cgroup_limit("0::/service\n", &limits);

        // Assert
        assert_eq!(detected, None);
    }

    #[test]
    fn should_cap_the_server_for_a_small_container() {
        // Arrange
        let mut config = CassieRuntimeConfig::default();
        config.limits.query_memory_budget_bytes = 128 * MIB;
        config.limits.pgwire_max_connections = 2048;
        config.limits.max_query_workers = 1024;
        config.limits.parallel_scan_workers = 16;
        config.limits.parallel_scoring_workers = 16;
        config.limits.parallel_aggregation_workers = 16;

        // Act
        apply_container_limits(&mut config, Some(512 * MIB), 1).expect("small server profile");

        // Assert
        assert_eq!(config.storage_memory_budget_bytes, Some(192 * MIB));
        assert_eq!(config.limits.query_memory_budget_bytes, 64 * MIB);
        assert_eq!(config.limits.execution_result_cache_max_bytes, 16 * MIB);
        assert_eq!(config.limits.max_query_workers, 1);
        assert_eq!(config.limits.parallel_scan_workers, 1);
        assert_eq!(config.limits.parallel_scoring_workers, 1);
        assert_eq!(config.limits.parallel_aggregation_workers, 1);
        assert_eq!(config.limits.max_password_auth_workers, 1);
        assert_eq!(config.limits.rest_max_blocking_workers, 1);
        assert_eq!(config.limits.pgwire_max_connections, 64);
        assert_eq!(config.limits.rest_max_connections, 32);
        assert_eq!(config.limits.pgwire_max_pending_handshakes, 4);
        assert_eq!(config.limits.pgwire_max_overflow_connections, 4);
    }

    #[test]
    fn should_limit_workers_by_the_accounted_query_envelope() {
        // Arrange
        let mut config = CassieRuntimeConfig::default();
        config.limits.query_memory_budget_bytes = 24 * MIB;

        // Act
        apply_container_limits(&mut config, Some(512 * MIB), 8).expect("small server profile");

        // Assert
        assert_eq!(config.limits.query_memory_budget_bytes, 24 * MIB);
        assert_eq!(config.limits.max_query_workers, 2);
        assert_eq!(config.limits.rest_max_blocking_workers, 2);
    }

    #[test]
    fn should_preserve_stricter_explicit_container_limits() {
        // Arrange
        let mut config = CassieRuntimeConfig {
            storage_memory_budget_bytes: Some(64 * MIB),
            storage_memtable_size_bytes: Some(16 * MIB),
            ..CassieRuntimeConfig::default()
        };
        config.limits.max_query_workers = 2;
        config.limits.query_memory_budget_bytes = 4 * MIB;
        config.limits.pgwire_max_connections = 5;
        config.limits.pgwire_max_pending_handshakes = 1;
        config.limits.execution_result_cache_max_bytes = 0;

        // Act
        apply_container_limits(&mut config, Some(512 * MIB), 8).expect("small server profile");

        // Assert
        assert_eq!(config.storage_memory_budget_bytes, Some(64 * MIB));
        assert_eq!(config.storage_memtable_size_bytes, Some(16 * MIB));
        assert_eq!(config.limits.max_query_workers, 2);
        assert_eq!(config.limits.query_memory_budget_bytes, 4 * MIB);
        assert_eq!(config.limits.pgwire_max_connections, 5);
        assert_eq!(config.limits.pgwire_max_pending_handshakes, 1);
        assert_eq!(config.limits.execution_result_cache_max_bytes, 0);
    }

    #[test]
    fn should_keep_existing_server_limits_without_a_finite_cgroup() {
        // Arrange
        let mut config = CassieRuntimeConfig::default();

        // Act
        apply_container_limits(&mut config, None, 1).expect("existing server profile");

        // Assert
        assert!(config.storage_memory_budget_bytes.is_none());
        assert_eq!(config.limits.max_query_workers, 64);
        assert_eq!(config.limits.pgwire_max_connections, 256);
    }

    #[test]
    fn should_reject_a_cgroup_too_small_to_derive_storage_capacity() {
        // Arrange
        let mut config = CassieRuntimeConfig::default();

        // Act
        let error = apply_container_limits(&mut config, Some(4), 1)
            .expect_err("cannot assign nonzero native pools from four bytes");

        // Assert
        assert!(error.to_string().contains("cgroup memory limit"), "{error}");
    }
}
