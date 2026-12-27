use cassie::config::CassieRuntimeLimits;
use cassie::CassieRuntimeConfig;
use cassie_runtime::CassieError;
use cassie_storage::adapter::Midge;
use std::num::NonZeroUsize;

#[cfg(any(target_os = "linux", test))]
use std::io;
#[cfg(any(target_os = "linux", test))]
use std::path::{Component, Path};

const NOMINAL_CONNECTION_BYTES: usize = 2 * 1024 * 1024;
const AUTH_WORKER_MEMORY_SHARE: usize = 128 * 1024 * 1024;
/// Shared query memory set aside for each worker a container may run.
const TYPICAL_QUERY_BYTES: usize = 10 * 1024 * 1024;

/// Blocking threads for work that no connection asks for: opening and closing storage,
/// operator feedback, TLS identities, files and name lookups.
const SERVER_THREADS: usize = 32;

#[cfg(any(test, all(target_os = "linux", target_env = "gnu")))]
mod allocator;
#[cfg(any(test, target_os = "linux"))]
mod huge_pages;

pub(super) struct ServerResourceProfile {
    memory_limit: Option<usize>,
    parallelism: Option<NonZeroUsize>,
    cloud_storage: bool,
}

impl ServerResourceProfile {
    pub(super) fn detect() -> Self {
        Self {
            memory_limit: detected_cgroup_memory_limit(),
            parallelism: std::thread::available_parallelism().ok(),
            cloud_storage: Midge::environment_uses_cloud_storage(),
        }
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    pub(super) fn apply_allocator_policy(&self) -> allocator::ArenaOutcome {
        allocator::ArenaOutcome::apply(self)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn apply_huge_page_policy(&self) -> huge_pages::HugePageOutcome {
        huge_pages::HugePageOutcome::apply(self)
    }
}

/// The most blocking threads that the server needs at once.
///
/// A connection runs one statement at a time, and a statement that waits for another
/// transaction keeps its thread. With fewer threads than statements, the waiting ones can
/// hold all of them, and the transaction they wait for cannot go on. The runtime starts a
/// thread only when it needs one, so a high limit costs nothing by itself.
pub(super) fn blocking_threads(limits: &CassieRuntimeLimits) -> usize {
    [
        limits.pgwire_max_connections,
        limits.rest_max_blocking_workers,
        limits.max_password_auth_workers,
    ]
    .into_iter()
    .fold(SERVER_THREADS, usize::saturating_add)
}

pub(super) fn configure(
    config: &mut CassieRuntimeConfig,
    profile: &ServerResourceProfile,
) -> Result<Option<NonZeroUsize>, CassieError> {
    let memory_limit = profile.memory_limit;
    let parallelism = profile.parallelism.map_or(1, NonZeroUsize::get);
    let cloud_storage = profile.cloud_storage;
    let ignores_cloud_runtime_budget = cloud_storage
        && config
            .storage_cloud_wal_recovery_memory_budget_bytes
            .is_none()
        && config.storage_memory_budget_bytes.is_some();
    let ignores_cloud_memtable = cloud_storage && config.storage_memtable_size_bytes.is_some();
    if ignores_cloud_runtime_budget || ignores_cloud_memtable {
        tracing::warn!(
            ignored_storage_memory_budget_bytes = ignores_cloud_runtime_budget,
            ignored_storage_memtable_size_bytes = ignores_cloud_memtable,
            "Cloud storage ignored native memory overrides"
        );
    }
    apply_container_limits(
        config,
        memory_limit,
        parallelism,
        || Midge::automatic_memory_budget_bytes().map_err(CassieError::from),
        cloud_storage,
    )?;
    if let Some(memory_limit) = memory_limit {
        let limits = &config.limits;
        tracing::info!(
            cgroup_memory_limit_bytes = memory_limit,
            effective_cpus = parallelism,
            query_memory_budget_bytes = limits.query_memory_budget_bytes,
            shared_query_memory_budget_bytes = limits
                .shared_query_memory_budget_bytes
                .map_or(0, NonZeroUsize::get),
            execution_result_cache_max_bytes = limits.execution_result_cache_max_bytes,
            lane_cache_max_bytes = limits.lane_cache_max_bytes,
            row_cache_max_bytes = limits.row_cache_max_bytes,
            repeatable_read_history_memory_budget_bytes =
                limits.repeatable_read_history_memory_budget_bytes,
            repeatable_read_history_aggregate_memory_budget_bytes =
                limits.effective_repeatable_read_history_aggregate_memory_budget_bytes(),
            query_workers = limits.max_query_workers,
            parallel_scan_workers = limits.parallel_scan_workers,
            parallel_scoring_workers = limits.parallel_scoring_workers,
            parallel_aggregation_workers = limits.parallel_aggregation_workers,
            password_workers = limits.max_password_auth_workers,
            pgwire_connections = limits.pgwire_max_connections,
            pgwire_pending_handshakes = limits.pgwire_max_pending_handshakes,
            pgwire_overflow_connections = limits.pgwire_max_overflow_connections,
            rest_connections = limits.rest_max_connections,
            rest_pending_tls_handshakes = limits.rest_max_pending_tls_handshakes,
            rest_overflow_connections = limits.rest_max_overflow_connections,
            rest_blocking_workers = limits.rest_max_blocking_workers,
            "Configured Cassie limits from the detected cgroup"
        );
    }
    Ok(cloud_runtime_flush_cap(memory_limit, cloud_storage))
}

fn cloud_runtime_flush_cap(
    memory_limit: Option<usize>,
    cloud_storage: bool,
) -> Option<NonZeroUsize> {
    if !cloud_storage {
        return None;
    }
    memory_limit.and_then(|bytes| NonZeroUsize::new(bytes / 16))
}

fn apply_container_limits(
    config: &mut CassieRuntimeConfig,
    memory_limit: Option<usize>,
    parallelism: usize,
    automatic_native_budget: impl FnOnce() -> Result<usize, CassieError>,
    cloud_storage: bool,
) -> Result<(), CassieError> {
    let Some(memory_limit) = memory_limit else {
        return Ok(());
    };
    let Some(query_allowance) = NonZeroUsize::new(memory_limit / 8) else {
        return Err(CassieError::ResourceLimit(format!(
            "cgroup memory limit of {memory_limit} bytes cannot fit native storage and query budgets"
        )));
    };
    let storage_cap = query_allowance.get() * 3;
    if !cloud_storage {
        let budget = config
            .storage_memory_budget_bytes
            .map_or_else(automatic_native_budget, Ok)?;
        config.storage_memory_budget_bytes = Some(budget.min(storage_cap));
    } else if config.storage_memory_budget_bytes.is_none()
        || config
            .storage_cloud_wal_recovery_memory_budget_bytes
            .is_none()
    {
        let budget = automatic_native_budget()?;
        if storage_cap < budget {
            // Keep automatic replay sized for the state admitted before the runtime cap.
            config.storage_memory_budget_bytes = Some(storage_cap);
            config
                .storage_cloud_wal_recovery_memory_budget_bytes
                .get_or_insert(budget);
        }
    }
    let limits = &mut config.limits;
    let auxiliary_cap = memory_limit / 32;
    limits.execution_result_cache_max_bytes =
        limits.execution_result_cache_max_bytes.min(auxiliary_cap);
    limits.lane_cache_max_bytes = limits.lane_cache_max_bytes.min(auxiliary_cap);
    limits.row_cache_max_bytes = limits.row_cache_max_bytes.min(auxiliary_cap);
    limits.repeatable_read_history_memory_budget_bytes = limits
        .repeatable_read_history_memory_budget_bytes
        .min(auxiliary_cap);
    if let Some(requested) = &mut limits.repeatable_read_history_aggregate_memory_budget_bytes {
        *requested = (*requested).min(auxiliary_cap);
    }
    let shared_query_budget = limits
        .shared_query_memory_budget_bytes
        .map_or(query_allowance, |requested| requested.min(query_allowance));
    limits.shared_query_memory_budget_bytes = Some(shared_query_budget);
    limits.query_memory_budget_bytes = limits
        .query_memory_budget_bytes
        .min(shared_query_budget.get());
    // One query may use far more than most do, so the largest one does not
    // decide how many may run. The shared budget still bounds them together.
    let worker_memory = limits
        .query_memory_budget_bytes
        .clamp(1, TYPICAL_QUERY_BYTES);
    let worker_cap = shared_query_budget.get() / worker_memory;
    let cpu_cap = parallelism.max(1);
    limits.max_query_workers = limits.max_query_workers.min(cpu_cap).min(worker_cap);
    limits.parallel_scan_workers = limits.parallel_scan_workers.min(cpu_cap);
    limits.parallel_scoring_workers = limits.parallel_scoring_workers.min(cpu_cap);
    limits.parallel_aggregation_workers = limits.parallel_aggregation_workers.min(cpu_cap);
    limits.rest_max_blocking_workers = limits
        .rest_max_blocking_workers
        .min(limits.max_query_workers);

    limits.max_password_auth_workers = limits
        .max_password_auth_workers
        .min(cpu_cap)
        .min((memory_limit / AUTH_WORKER_MEMORY_SHARE).max(1));
    let handshake_cap = limits.max_password_auth_workers.saturating_mul(4);
    let pgwire_cap = (memory_limit / 16 / NOMINAL_CONNECTION_BYTES).max(1);
    let rest_cap = (memory_limit / 32 / NOMINAL_CONNECTION_BYTES).max(1);
    limits.pgwire_max_connections = limits.pgwire_max_connections.min(pgwire_cap);
    limits.rest_max_connections = limits.rest_max_connections.min(rest_cap);
    let pgwire_handshake_cap = handshake_cap.min(limits.pgwire_max_connections);
    let rest_handshake_cap = handshake_cap.min(limits.rest_max_connections);
    limits.pgwire_max_pending_handshakes = limits
        .pgwire_max_pending_handshakes
        .min(pgwire_handshake_cap);
    limits.pgwire_max_overflow_connections = limits
        .pgwire_max_overflow_connections
        .min(pgwire_handshake_cap);
    limits.rest_max_pending_tls_handshakes = limits
        .rest_max_pending_tls_handshakes
        .min(rest_handshake_cap);
    limits.rest_max_overflow_connections =
        limits.rest_max_overflow_connections.min(rest_handshake_cap);
    Ok(())
}

#[cfg(target_os = "linux")]
fn detected_cgroup_memory_limit() -> Option<usize> {
    cgroup_memory_limit_from(|path| std::fs::read_to_string(path))
}

#[cfg(not(target_os = "linux"))]
fn detected_cgroup_memory_limit() -> Option<usize> {
    None
}

#[cfg(any(target_os = "linux", test))]
fn cgroup_memory_limit_from(read: impl Fn(&Path) -> io::Result<String>) -> Option<usize> {
    let membership = read(Path::new("/proc/self/cgroup")).ok()?;
    let membership = membership
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .and_then(absolute_cgroup_path)?;
    let mountinfo = read(Path::new("/proc/self/mountinfo")).ok()?;
    let mountpoint = Path::new("/sys/fs/cgroup");
    let mut mounts = mountinfo.lines().filter_map(|line| {
        let (info, device) = line.split_once(" - ")?;
        let mut fields = info.split_whitespace().skip(3);
        let root = fields.next()?;
        (Path::new(fields.next()?) == mountpoint).then_some((root, device))
    });
    let (root, device) = mounts.next()?;
    if mounts.next().is_some() || device.split_whitespace().next()? != "cgroup2" {
        return None;
    }
    let root = absolute_cgroup_path(root)?;
    let path = mountpoint.join(membership.strip_prefix(root).ok()?);
    let mut finite = None;
    for ancestor in path
        .ancestors()
        .take_while(|path| path.starts_with(mountpoint))
    {
        let limit = match read(&ancestor.join("memory.max")) {
            Ok(value) if value.trim() == "max" => continue,
            Ok(value) => value.trim().parse::<usize>().ok()?,
            // A leaf without the memory controller can inherit a finite cap.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        finite = Some(finite.map_or(limit, |previous: usize| previous.min(limit)));
    }
    finite
}

#[cfg(any(target_os = "linux", test))]
fn absolute_cgroup_path(value: &str) -> Option<&Path> {
    let path = Path::new(value);
    (path.is_absolute()
        && !value.contains('\\')
        && !path
            .components()
            .any(|component| component == Component::ParentDir))
    .then_some(path)
}

#[cfg(test)]
mod allocator_tests;

#[cfg(test)]
#[path = "server_resources/storage_memory_tests.rs"]
mod storage_memory_tests;

#[cfg(test)]
mod tests {
    use super::{
        apply_container_limits, blocking_threads, cgroup_memory_limit_from,
        cloud_runtime_flush_cap, CassieRuntimeConfig, CassieRuntimeLimits, NonZeroUsize, Path,
    };
    use std::collections::BTreeMap;
    use std::io;

    const MIB: usize = 1024 * 1024;
    const MOUNT: &str = "12 3 0:100 /service /sys/fs/cgroup ro,nosuid - cgroup2 cgroup rw\n";

    #[test]
    fn should_allow_a_blocking_thread_for_all_work_the_limits_admit() {
        // Arrange
        let limits = |pgwire, rest, password| CassieRuntimeLimits {
            pgwire_max_connections: pgwire,
            rest_max_blocking_workers: rest,
            max_password_auth_workers: password,
            ..CassieRuntimeLimits::default()
        };

        // Act
        let threads = [
            CassieRuntimeLimits::default(),
            limits(700, 64, 8),
            limits(1, 2, 3),
            limits(usize::MAX, 1, 1),
        ]
        .map(|limits| blocking_threads(&limits));

        // Assert
        assert_eq!(threads, [360, 804, 38, usize::MAX]);
    }

    #[test]
    fn should_derive_a_positive_runtime_flush_cap_for_finite_cloud_cgroups() {
        // Arrange
        let reported = Some(512 * MIB);

        // Act
        let cloud = cloud_runtime_flush_cap(reported, true);
        let local = cloud_runtime_flush_cap(reported, false);
        let unbounded = cloud_runtime_flush_cap(None, true);
        let rounded_to_zero = cloud_runtime_flush_cap(Some(15), true);

        // Assert
        assert_eq!(cloud, NonZeroUsize::new(32 * MIB));
        assert_eq!(local, None);
        assert_eq!(unbounded, None);
        assert_eq!(rounded_to_zero, None);
    }

    fn cgroup_limit(membership: &str, limits: &[(&str, &str)]) -> Option<usize> {
        let mut files = BTreeMap::from([
            ("/proc/self/cgroup", membership),
            ("/proc/self/mountinfo", MOUNT),
        ]);
        files.extend(limits.iter().copied());
        cgroup_memory_limit_from(|path| read_fixture(&files, path))
    }

    fn read_fixture(files: &BTreeMap<&str, &str>, path: &Path) -> io::Result<String> {
        path.to_str()
            .and_then(|path| files.get(path))
            .map(ToString::to_string)
            .ok_or_else(|| io::ErrorKind::NotFound.into())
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
    fn should_read_a_finite_cgroup_limit_inherited_by_an_uncontrolled_leaf() {
        // Arrange
        let limits = [
            ("/sys/fs/cgroup/memory.max", "max\n"),
            ("/sys/fs/cgroup/team/memory.max", "536870912\n"),
        ];

        // Act
        let detected = cgroup_limit("0::/service/team/worker\n", &limits);

        // Assert
        assert_eq!(detected, Some(512 * MIB));
    }

    #[test]
    fn should_keep_a_zero_cgroup_memory_limit_finite() {
        // Arrange
        let limits = [("/sys/fs/cgroup/memory.max", "0\n")];

        // Act
        let detected = cgroup_limit("0::/service\n", &limits);

        // Assert
        assert_eq!(detected, Some(0));
    }

    #[test]
    fn should_detect_a_finite_private_cgroup_namespace_root() {
        // Arrange
        let files = BTreeMap::from([
            ("/proc/self/cgroup", "0::/\n"),
            (
                "/proc/self/mountinfo",
                "12 3 0:100 / /sys/fs/cgroup ro,nosuid - cgroup2 cgroup rw\n",
            ),
            ("/sys/fs/cgroup/memory.max", "536870912\n"),
        ]);

        // Act
        let detected = cgroup_memory_limit_from(|path| read_fixture(&files, path));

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
    fn should_decline_an_ambiguous_cgroup_mount() {
        // Arrange
        let mounts =
            format!("{MOUNT}13 3 0:101 /service/team /sys/fs/cgroup ro - cgroup2 cgroup rw\n");
        let files = BTreeMap::from([
            ("/proc/self/cgroup", "0::/service/team\n"),
            ("/proc/self/mountinfo", mounts.as_str()),
            ("/sys/fs/cgroup/memory.max", "268435456\n"),
            ("/sys/fs/cgroup/team/memory.max", "134217728\n"),
        ]);

        // Act
        let detected = cgroup_memory_limit_from(|path| read_fixture(&files, path));

        // Assert
        assert_eq!(detected, None);
    }

    #[test]
    fn should_decline_a_cgroup_mount_hidden_by_another_filesystem() {
        // Arrange
        let mounts = format!("{MOUNT}13 3 0:101 / /sys/fs/cgroup ro - tmpfs tmpfs rw\n");
        let files = BTreeMap::from([
            ("/proc/self/cgroup", "0::/service/team\n"),
            ("/proc/self/mountinfo", mounts.as_str()),
            ("/sys/fs/cgroup/team/memory.max", "134217728\n"),
        ]);

        // Act
        let detected = cgroup_memory_limit_from(|path| read_fixture(&files, path));

        // Assert
        assert_eq!(detected, None);
    }

    #[test]
    fn should_decline_an_inaccessible_cgroup_limit() {
        // Arrange
        let files = BTreeMap::from([
            ("/proc/self/cgroup", "0::/service/team\n"),
            ("/proc/self/mountinfo", MOUNT),
            ("/sys/fs/cgroup/memory.max", "536870912\n"),
        ]);

        // Act
        let detected = cgroup_memory_limit_from(|path| {
            if path == Path::new("/sys/fs/cgroup/team/memory.max") {
                Err(io::ErrorKind::PermissionDenied.into())
            } else {
                read_fixture(&files, path)
            }
        });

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
        apply_container_limits(&mut config, Some(512 * MIB), 1, || Ok(256 * MIB), false)
            .expect("small server profile");

        // Assert
        assert_eq!(config.storage_memory_budget_bytes, Some(192 * MIB));
        assert_eq!(config.limits.query_memory_budget_bytes, 64 * MIB);
        assert_eq!(
            config
                .limits
                .shared_query_memory_budget_bytes
                .map(std::num::NonZeroUsize::get),
            Some(64 * MIB)
        );
        assert_eq!(config.limits.execution_result_cache_max_bytes, 16 * MIB);
        assert_eq!(config.limits.lane_cache_max_bytes, 16 * MIB);
        assert_eq!(config.limits.row_cache_max_bytes, 16 * MIB);
        assert_eq!(config.limits.max_query_workers, 1);
        assert_eq!(config.limits.parallel_scan_workers, 1);
        assert_eq!(config.limits.parallel_scoring_workers, 1);
        assert_eq!(config.limits.parallel_aggregation_workers, 1);
        assert_eq!(config.limits.max_password_auth_workers, 1);
        assert_eq!(config.limits.rest_max_blocking_workers, 1);
        assert_eq!(config.limits.pgwire_max_connections, 16);
        assert_eq!(config.limits.rest_max_connections, 8);
        assert_eq!(config.limits.pgwire_max_pending_handshakes, 4);
        assert_eq!(config.limits.pgwire_max_overflow_connections, 4);
    }

    #[test]
    fn should_size_workers_by_a_typical_query_given_a_larger_query_budget() {
        // Arrange
        let budgets = [None, Some(24 * MIB), Some(5 * MIB)];

        // Act
        let limits = budgets.map(|budget| {
            let mut config = CassieRuntimeConfig::default();
            if let Some(budget) = budget {
                config.limits.query_memory_budget_bytes = budget;
            }
            apply_container_limits(&mut config, Some(512 * MIB), 16, || Ok(256 * MIB), false)
                .expect("small server profile");
            config.limits
        });

        // Assert
        assert_eq!(
            limits
                .each_ref()
                .map(|limits| (limits.query_memory_budget_bytes, limits.max_query_workers)),
            [(64 * MIB, 6), (24 * MIB, 6), (5 * MIB, 12)]
        );
        for limits in limits {
            assert_eq!(limits.rest_max_blocking_workers, limits.max_query_workers);
        }
    }

    #[test]
    fn should_cap_an_explicit_shared_query_memory_limit_at_the_container_allowance() {
        // Arrange
        let profiles = [(4 * MIB, 4 * MIB), (128 * MIB, 64 * MIB)];

        // Act
        let limits = profiles.map(|(requested, _)| {
            let mut config = CassieRuntimeConfig::default();
            config.limits.shared_query_memory_budget_bytes = std::num::NonZeroUsize::new(requested);
            apply_container_limits(&mut config, Some(512 * MIB), 8, || Ok(256 * MIB), true)
                .expect("finite cloud profile");
            config.limits
        });

        // Assert
        for (limits, (_, expected)) in limits.iter().zip(profiles) {
            assert_eq!(
                limits
                    .shared_query_memory_budget_bytes
                    .map(std::num::NonZeroUsize::get),
                Some(expected)
            );
            assert!(limits.query_memory_budget_bytes <= expected);
            assert!(limits.max_query_workers >= 1);
        }
    }

    #[test]
    fn should_cap_aggregate_history_independently_of_the_family_limit() {
        // Arrange
        let profiles = [
            (24 * MIB, None, 16 * MIB, 16 * MIB),
            (4 * MIB, Some(24 * MIB), 4 * MIB, 16 * MIB),
            (8 * MIB, Some(2 * MIB), 8 * MIB, 2 * MIB),
            (8 * MIB, Some(0), 8 * MIB, 0),
        ];

        // Act
        let limits = profiles.map(|(family, aggregate, _, _)| {
            let mut config = CassieRuntimeConfig::default();
            config.limits.repeatable_read_history_memory_budget_bytes = family;
            config
                .limits
                .repeatable_read_history_aggregate_memory_budget_bytes = aggregate;
            apply_container_limits(&mut config, Some(512 * MIB), 8, || Ok(256 * MIB), true)
                .expect("finite cloud profile");
            config.limits
        });

        // Assert
        for (limits, (_, _, family, aggregate)) in limits.iter().zip(profiles) {
            assert_eq!(limits.repeatable_read_history_memory_budget_bytes, family);
            assert_eq!(
                limits.effective_repeatable_read_history_aggregate_memory_budget_bytes(),
                aggregate
            );
        }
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
        apply_container_limits(
            &mut config,
            Some(512 * MIB),
            8,
            || panic!("explicit storage memory does not need automatic sizing"),
            false,
        )
        .expect("small server profile");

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
        apply_container_limits(
            &mut config,
            None,
            1,
            || panic!("unlimited cgroup does not need automatic sizing"),
            false,
        )
        .expect("existing server profile");

        // Assert
        assert!(config.storage_memory_budget_bytes.is_none());
        assert!(config.limits.shared_query_memory_budget_bytes.is_none());
        assert_eq!(config.limits.max_query_workers, 64);
        assert_eq!(config.limits.pgwire_max_connections, 256);
    }

    #[test]
    fn should_reject_a_cgroup_too_small_to_derive_storage_capacity() {
        // Arrange
        let mut config = CassieRuntimeConfig::default();

        // Act
        let error = apply_container_limits(
            &mut config,
            Some(4),
            1,
            || panic!("invalid cgroup limit is rejected before automatic sizing"),
            false,
        )
        .expect_err("cannot assign nonzero native pools from four bytes");

        // Assert
        assert!(error.to_string().contains("cgroup memory limit"), "{error}");
    }

    #[test]
    fn should_keep_the_native_automatic_budget_below_a_larger_cgroup_ceiling() {
        // Arrange
        let mut config = CassieRuntimeConfig::default();
        let automatic = 512 * MIB;

        // Act
        apply_container_limits(
            &mut config,
            Some(8 * 1024 * MIB),
            1,
            || Ok(automatic),
            false,
        )
        .expect("server profile");

        // Assert
        assert_eq!(config.storage_memory_budget_bytes, Some(automatic));
    }
}
