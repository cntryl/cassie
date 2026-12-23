use std::num::NonZeroUsize;

use super::{
    parse_bool_from, parse_operator_switching_enabled_from, parse_u16_from, parse_u64_from,
    parse_usize_from, parse_usize_min_from, CassieRuntimeConfigError, CassieRuntimeLimits,
    ExecutionResultCacheEnabled, PgwireSortSpillLimits,
};

const PGWIRE_MAX_CONNECTIONS: &str = "CASSIE_PGWIRE_MAX_CONNECTIONS";
const REST_MAX_CONNECTIONS: &str = "CASSIE_REST_MAX_CONNECTIONS";
const PGWIRE_MAX_PENDING_HANDSHAKES: &str = "CASSIE_PGWIRE_MAX_PENDING_HANDSHAKES";
const REST_MAX_PENDING_TLS_HANDSHAKES: &str = "CASSIE_REST_MAX_PENDING_TLS_HANDSHAKES";
const PGWIRE_MAX_OVERFLOW_CONNECTIONS: &str = "CASSIE_PGWIRE_MAX_OVERFLOW_CONNECTIONS";
const REST_MAX_OVERFLOW_CONNECTIONS: &str = "CASSIE_REST_MAX_OVERFLOW_CONNECTIONS";
const MAX_PASSWORD_AUTH_WORKERS: &str = "CASSIE_MAX_PASSWORD_AUTH_WORKERS";
const REST_MAX_BLOCKING_WORKERS: &str = "CASSIE_REST_MAX_BLOCKING_WORKERS";
const AGGREGATE_HISTORY_MEMORY_BUDGET: &str =
    "CASSIE_REPEATABLE_READ_HISTORY_AGGREGATE_MEMORY_BUDGET_BYTES";
const PGWIRE_SORT_SPILL_MEMORY: &str = "CASSIE_PGWIRE_SORT_SPILL_MEMORY_BYTES";
const PGWIRE_SORT_SPILL_DISK: &str = "CASSIE_PGWIRE_SORT_SPILL_DISK_BYTES";
const PGWIRE_SORT_SPILL_OWNERS: &str = "CASSIE_PGWIRE_SORT_SPILL_MAX_OWNERS";
const MAX_ADMISSION_PERMITS: usize = tokio::sync::Semaphore::MAX_PERMITS;

impl CassieRuntimeLimits {
    #[must_use]
    pub fn effective_repeatable_read_history_aggregate_memory_budget_bytes(&self) -> usize {
        self.repeatable_read_history_aggregate_memory_budget_bytes
            .unwrap_or(self.repeatable_read_history_memory_budget_bytes)
    }

    /// # Errors
    /// Returns an error when a semaphore-backed admission limit exceeds the supported range.
    #[doc(hidden)]
    pub fn validate_admission_limits(&self) -> Result<(), CassieRuntimeConfigError> {
        for (key, permits) in [
            (PGWIRE_MAX_CONNECTIONS, self.pgwire_max_connections),
            (REST_MAX_CONNECTIONS, self.rest_max_connections),
            (
                PGWIRE_MAX_PENDING_HANDSHAKES,
                self.pgwire_max_pending_handshakes,
            ),
            (
                REST_MAX_PENDING_TLS_HANDSHAKES,
                self.rest_max_pending_tls_handshakes,
            ),
            (
                PGWIRE_MAX_OVERFLOW_CONNECTIONS,
                self.pgwire_max_overflow_connections,
            ),
            (
                REST_MAX_OVERFLOW_CONNECTIONS,
                self.rest_max_overflow_connections,
            ),
            (MAX_PASSWORD_AUTH_WORKERS, self.max_password_auth_workers),
            (REST_MAX_BLOCKING_WORKERS, self.rest_max_blocking_workers),
        ] {
            validate_admission_limit(key, permits)?;
        }
        if let Some(spill) = self.pgwire_sort_spill {
            validate_sort_spill(spill)?;
        }
        Ok(())
    }
}

fn invalid_admission_limit(key: &'static str) -> CassieRuntimeConfigError {
    CassieRuntimeConfigError::InvalidAdmissionLimit {
        key,
        max: MAX_ADMISSION_PERMITS,
    }
}

fn validate_admission_limit(
    key: &'static str,
    permits: usize,
) -> Result<(), CassieRuntimeConfigError> {
    if permits > MAX_ADMISSION_PERMITS {
        return Err(invalid_admission_limit(key));
    }
    Ok(())
}

fn parse_admission_limit(
    env_reader: &impl Fn(&str) -> Option<String>,
    key: &'static str,
    fallback: usize,
) -> Result<usize, CassieRuntimeConfigError> {
    let permits = if let Some(value) = env_reader(key) {
        match value.parse::<usize>() {
            Ok(permits) => permits,
            Err(error) if *error.kind() == std::num::IntErrorKind::PosOverflow => {
                // Parsing can report overflow before it reaches a malformed suffix.
                let digits = value.strip_prefix('+').unwrap_or(&value);
                if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(invalid_admission_limit(key));
                }
                fallback
            }
            Err(_) => fallback,
        }
    } else {
        fallback
    };
    validate_admission_limit(key, permits)?;
    Ok(permits.max(1))
}

pub(super) fn read_runtime_env_value(
    key: &str,
    value: Result<String, std::env::VarError>,
) -> Option<String> {
    match value {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotUnicode(value))
            if matches!(
                key,
                PGWIRE_SORT_SPILL_MEMORY | PGWIRE_SORT_SPILL_DISK | PGWIRE_SORT_SPILL_OWNERS
            ) =>
        {
            // Keep an explicitly malformed setting present for the numeric parser.
            Some(value.to_string_lossy().into_owned())
        }
        Err(_) => None,
    }
}

fn validate_sort_spill(limits: PgwireSortSpillLimits) -> Result<(), CassieRuntimeConfigError> {
    validate_admission_limit(PGWIRE_SORT_SPILL_OWNERS, limits.max_owners.get())?;
    if u64::try_from(limits.max_owners.get())
        .ok()
        .and_then(|owners| limits.disk_bytes.get().checked_mul(owners))
        .is_none()
    {
        return Err(CassieRuntimeConfigError::PgwireSortSpillDiskOverflow);
    }
    Ok(())
}

fn sort_spill_from_env(
    env_reader: &impl Fn(&str) -> Option<String>,
    fallback: Option<PgwireSortSpillLimits>,
) -> Result<Option<PgwireSortSpillLimits>, CassieRuntimeConfigError> {
    let values = [
        env_reader(PGWIRE_SORT_SPILL_MEMORY),
        env_reader(PGWIRE_SORT_SPILL_DISK),
        env_reader(PGWIRE_SORT_SPILL_OWNERS),
    ];
    match values {
        [None, None, None] => Ok(fallback),
        [Some(memory), Some(disk), Some(owners)] => {
            let limits = PgwireSortSpillLimits {
                memory_bytes: parse_sort_spill_limit(&memory, PGWIRE_SORT_SPILL_MEMORY)?,
                disk_bytes: parse_sort_spill_limit(&disk, PGWIRE_SORT_SPILL_DISK)?,
                max_owners: parse_sort_spill_limit(&owners, PGWIRE_SORT_SPILL_OWNERS)?,
            };
            validate_sort_spill(limits)?;
            Ok(Some(limits))
        }
        _ => Err(CassieRuntimeConfigError::IncompletePgwireSortSpill),
    }
}

fn parse_sort_spill_limit<T: std::str::FromStr>(
    raw: &str,
    key: &'static str,
) -> Result<T, CassieRuntimeConfigError> {
    raw.trim()
        .parse()
        .map_err(|_| CassieRuntimeConfigError::InvalidPgwireSortSpillLimit { key })
}

fn shared_query_memory_budget_from_env(
    env_reader: &impl Fn(&str) -> Option<String>,
    fallback: Option<NonZeroUsize>,
) -> Result<Option<NonZeroUsize>, CassieRuntimeConfigError> {
    Ok(env_reader("CASSIE_SHARED_QUERY_MEMORY_BUDGET_BYTES")
        .map(|raw| {
            raw.trim()
                .parse::<NonZeroUsize>()
                .map_err(|_| CassieRuntimeConfigError::InvalidSharedQueryMemoryBudget)
        })
        .transpose()?
        .or(fallback))
}

fn aggregate_history_budget_from_env(
    env_reader: &impl Fn(&str) -> Option<String>,
    fallback: Option<usize>,
) -> Result<Option<usize>, CassieRuntimeConfigError> {
    Ok(env_reader(AGGREGATE_HISTORY_MEMORY_BUDGET)
        .map(|value| {
            value
                .trim()
                .parse::<usize>()
                .map_err(|_| CassieRuntimeConfigError::InvalidAggregateHistoryMemoryBudget)
        })
        .transpose()?
        .or(fallback))
}

fn result_cache_enabled_from(
    env_reader: &impl Fn(&str) -> Option<String>,
    defaults: &CassieRuntimeLimits,
) -> ExecutionResultCacheEnabled {
    if parse_bool_from(
        env_reader,
        "CASSIE_EXECUTION_RESULT_CACHE_ENABLED",
        defaults.execution_result_cache_enabled.is_enabled(),
    ) {
        ExecutionResultCacheEnabled::enabled()
    } else {
        ExecutionResultCacheEnabled::disabled()
    }
}

/// The decoded-lane and row cache byte budgets.
fn storage_cache_budgets_from(
    env_reader: &impl Fn(&str) -> Option<String>,
    defaults: &CassieRuntimeLimits,
) -> (usize, usize) {
    let lanes = parse_usize_from(
        env_reader,
        "CASSIE_LANE_CACHE_MAX_BYTES",
        defaults.lane_cache_max_bytes,
    );
    let rows = parse_usize_from(
        env_reader,
        "CASSIE_ROW_CACHE_MAX_BYTES",
        defaults.row_cache_max_bytes,
    );
    (lanes, rows)
}

pub(super) fn limits_from_env(
    env_reader: &impl Fn(&str) -> Option<String>,
    defaults: &CassieRuntimeLimits,
) -> Result<CassieRuntimeLimits, CassieRuntimeConfigError> {
    let (lane_cache_max_bytes, row_cache_max_bytes) =
        storage_cache_budgets_from(env_reader, defaults);
    Ok(CassieRuntimeLimits {
        query_timeout_ms: parse_u64_from(
            env_reader,
            "CASSIE_QUERY_TIMEOUT_MS",
            defaults.query_timeout_ms,
        ),
        max_result_rows: parse_usize_from(
            env_reader,
            "CASSIE_MAX_RESULT_ROWS",
            defaults.max_result_rows,
        ),
        cte_recursion_depth: parse_usize_from(
            env_reader,
            "CASSIE_CTE_RECURSION_DEPTH",
            defaults.cte_recursion_depth,
        ),
        query_memory_budget_bytes: parse_usize_from(
            env_reader,
            "CASSIE_QUERY_MEMORY_BUDGET_BYTES",
            defaults.query_memory_budget_bytes,
        ),
        shared_query_memory_budget_bytes: shared_query_memory_budget_from_env(
            env_reader,
            defaults.shared_query_memory_budget_bytes,
        )?,
        repeatable_read_history_memory_budget_bytes: parse_usize_from(
            env_reader,
            "CASSIE_REPEATABLE_READ_HISTORY_MEMORY_BUDGET_BYTES",
            defaults.repeatable_read_history_memory_budget_bytes,
        ),
        repeatable_read_history_aggregate_memory_budget_bytes: aggregate_history_budget_from_env(
            env_reader,
            defaults.repeatable_read_history_aggregate_memory_budget_bytes,
        )?,
        execution_result_cache_enabled: result_cache_enabled_from(env_reader, defaults),
        execution_result_cache_max_entries: parse_usize_from(
            env_reader,
            "CASSIE_EXECUTION_RESULT_CACHE_MAX_ENTRIES",
            defaults.execution_result_cache_max_entries,
        ),
        execution_result_cache_max_bytes: parse_usize_from(
            env_reader,
            "CASSIE_EXECUTION_RESULT_CACHE_MAX_BYTES",
            defaults.execution_result_cache_max_bytes,
        ),
        lane_cache_max_bytes,
        row_cache_max_bytes,
        plan_cache_entries: parse_usize_from(
            env_reader,
            "CASSIE_PLAN_CACHE_ENTRIES",
            defaults.plan_cache_entries,
        ),
        cf2_plan_ttl_seconds: parse_u64_from(
            env_reader,
            "CASSIE_CF2_PLAN_TTL_SECONDS",
            defaults.cf2_plan_ttl_seconds,
        ),
        cf2_plan_candidate_ttl_seconds: parse_u64_from(
            env_reader,
            "CASSIE_CF2_PLAN_CANDIDATE_TTL_SECONDS",
            defaults.cf2_plan_candidate_ttl_seconds,
        ),
        cf2_fulltext_stats_ttl_seconds: parse_u64_from(
            env_reader,
            "CASSIE_CF2_FULLTEXT_STATS_TTL_SECONDS",
            defaults.cf2_fulltext_stats_ttl_seconds,
        ),
        feedback_entries: parse_usize_from(
            env_reader,
            "CASSIE_FEEDBACK_ENTRIES",
            defaults.feedback_entries,
        ),
        feedback_ttl_seconds: parse_u64_from(
            env_reader,
            "CASSIE_FEEDBACK_TTL_SECONDS",
            defaults.feedback_ttl_seconds,
        ),
        operator_feedback_enabled: parse_bool_from(
            env_reader,
            "CASSIE_OPERATOR_FEEDBACK_ENABLED",
            defaults.operator_feedback_enabled,
        ),
        vectorized_joins_enabled: parse_bool_from(
            env_reader,
            "CASSIE_VECTORIZED_JOINS_ENABLED",
            defaults.vectorized_joins_enabled,
        ),
        vectorized_join_batch_size: parse_usize_from(
            env_reader,
            "CASSIE_VECTORIZED_JOIN_BATCH_SIZE",
            defaults.vectorized_join_batch_size,
        ),
        ..adaptive_limits_from_env(env_reader, defaults)?
    })
}

fn adaptive_limits_from_env(
    env_reader: &impl Fn(&str) -> Option<String>,
    defaults: &CassieRuntimeLimits,
) -> Result<CassieRuntimeLimits, CassieRuntimeConfigError> {
    Ok(CassieRuntimeLimits {
        adaptive_execution_enabled: parse_bool_from(
            env_reader,
            "CASSIE_ADAPTIVE_EXECUTION_ENABLED",
            defaults.adaptive_execution_enabled,
        ),
        adaptive_min_cost_savings_bps: parse_usize_from(
            env_reader,
            "CASSIE_ADAPTIVE_MIN_COST_SAVINGS_BPS",
            defaults.adaptive_min_cost_savings_bps,
        ),
        adaptive_min_confidence_bps: parse_u16_from(
            env_reader,
            "CASSIE_ADAPTIVE_MIN_CONFIDENCE_BPS",
            defaults.adaptive_min_confidence_bps,
        ),
        operator_switching_enabled: parse_operator_switching_enabled_from(
            env_reader,
            defaults.operator_switching_enabled,
        ),
        operator_switch_join_row_threshold: parse_usize_from(
            env_reader,
            "CASSIE_OPERATOR_SWITCH_JOIN_ROW_THRESHOLD",
            defaults.operator_switch_join_row_threshold,
        ),
        adaptive_candidate_min: parse_usize_from(
            env_reader,
            "CASSIE_ADAPTIVE_CANDIDATE_MIN",
            defaults.adaptive_candidate_min,
        ),
        adaptive_candidate_max: parse_usize_from(
            env_reader,
            "CASSIE_ADAPTIVE_CANDIDATE_MAX",
            defaults.adaptive_candidate_max,
        ),
        parallel_scan_workers: parse_usize_from(
            env_reader,
            "CASSIE_PARALLEL_SCAN_WORKERS",
            defaults.parallel_scan_workers,
        ),
        parallel_scoring_workers: parse_usize_from(
            env_reader,
            "CASSIE_PARALLEL_SCORING_WORKERS",
            defaults.parallel_scoring_workers,
        ),
        parallel_aggregation_workers: parse_usize_from(
            env_reader,
            "CASSIE_PARALLEL_AGGREGATION_WORKERS",
            defaults.parallel_aggregation_workers,
        ),
        max_query_workers: parse_usize_min_from(
            env_reader,
            "CASSIE_MAX_QUERY_WORKERS",
            defaults.max_query_workers,
            1,
        ),
        ..transport_limits_from_env(env_reader, defaults)?
    })
}

fn transport_limits_from_env(
    env_reader: &impl Fn(&str) -> Option<String>,
    defaults: &CassieRuntimeLimits,
) -> Result<CassieRuntimeLimits, CassieRuntimeConfigError> {
    Ok(CassieRuntimeLimits {
        pgwire_sort_spill: sort_spill_from_env(env_reader, defaults.pgwire_sort_spill)?,
        pgwire_max_connections: parse_admission_limit(
            env_reader,
            PGWIRE_MAX_CONNECTIONS,
            defaults.pgwire_max_connections,
        )?,
        rest_max_connections: parse_admission_limit(
            env_reader,
            REST_MAX_CONNECTIONS,
            defaults.rest_max_connections,
        )?,
        pgwire_max_pending_handshakes: parse_admission_limit(
            env_reader,
            PGWIRE_MAX_PENDING_HANDSHAKES,
            defaults.pgwire_max_pending_handshakes,
        )?,
        rest_max_pending_tls_handshakes: parse_admission_limit(
            env_reader,
            REST_MAX_PENDING_TLS_HANDSHAKES,
            defaults.rest_max_pending_tls_handshakes,
        )?,
        pgwire_max_overflow_connections: parse_admission_limit(
            env_reader,
            PGWIRE_MAX_OVERFLOW_CONNECTIONS,
            defaults.pgwire_max_overflow_connections,
        )?,
        rest_max_overflow_connections: parse_admission_limit(
            env_reader,
            REST_MAX_OVERFLOW_CONNECTIONS,
            defaults.rest_max_overflow_connections,
        )?,
        max_password_auth_workers: parse_admission_limit(
            env_reader,
            MAX_PASSWORD_AUTH_WORKERS,
            defaults.max_password_auth_workers,
        )?,
        rest_max_blocking_workers: parse_admission_limit(
            env_reader,
            REST_MAX_BLOCKING_WORKERS,
            defaults.rest_max_blocking_workers,
        )?,
        rest_max_sessions_per_user: parse_usize_min_from(
            env_reader,
            "CASSIE_REST_MAX_SESSIONS_PER_USER",
            defaults.rest_max_sessions_per_user,
            1,
        ),
        rest_write_timeout_ms: parse_u64_from(
            env_reader,
            "CASSIE_REST_WRITE_TIMEOUT_MS",
            defaults.rest_write_timeout_ms,
        )
        .max(1),
        pgwire_log_statement_failures: parse_bool_from(
            env_reader,
            "CASSIE_PGWIRE_LOG_STATEMENT_FAILURES",
            defaults.pgwire_log_statement_failures.is_enabled(),
        )
        .into(),
        pgwire_write_timeout_ms: parse_u64_from(
            env_reader,
            "CASSIE_PGWIRE_WRITE_TIMEOUT_MS",
            defaults.pgwire_write_timeout_ms,
        )
        .max(1),
        ..defaults.clone()
    })
}

#[cfg(test)]
mod shared_memory_tests {
    use super::*;

    #[test]
    fn should_require_positive_shared_query_memory_when_it_is_configured() {
        // Arrange
        let defaults = CassieRuntimeLimits::default();
        let key = "CASSIE_SHARED_QUERY_MEMORY_BUDGET_BYTES";

        // Act
        let unset = limits_from_env(&|_| None, &defaults).expect("unset limit");
        let configured =
            limits_from_env(&|name| (name == key).then(|| "4096".to_owned()), &defaults)
                .expect("positive limit");
        let zero = limits_from_env(&|name| (name == key).then(|| "0".to_owned()), &defaults);

        // Assert
        assert!(unset.shared_query_memory_budget_bytes.is_none());
        assert_eq!(
            configured
                .shared_query_memory_budget_bytes
                .map(std::num::NonZeroUsize::get),
            Some(4096)
        );
        assert!(matches!(
            zero,
            Err(CassieRuntimeConfigError::InvalidSharedQueryMemoryBudget)
        ));
    }
}

#[cfg(test)]
mod history_memory_tests {
    use crate::app::Cassie;
    use crate::config::CassieRuntimeConfig;

    const FAMILY: &str = "CASSIE_REPEATABLE_READ_HISTORY_MEMORY_BUDGET_BYTES";
    const AGGREGATE: &str = "CASSIE_REPEATABLE_READ_HISTORY_AGGREGATE_MEMORY_BUDGET_BYTES";

    #[test]
    fn should_report_the_effective_aggregate_history_limit() {
        // Arrange
        let profiles = [(None, 4096), (Some("8192"), 8192), (Some("2048"), 2048)];

        // Act
        let metrics = profiles.map(|(requested, _)| {
            let config = CassieRuntimeConfig::from_env_reader(|key| match key {
                FAMILY => Some("4096".to_owned()),
                AGGREGATE => requested.map(str::to_owned),
                _ => None,
            })
            .expect("history settings");
            let cassie = Cassie::new_in_memory_with_config(config).expect("configured engine");
            cassie.startup().expect("start configured engine");
            cassie.metrics()
        });

        // Assert
        for (readback, (_, expected)) in metrics.iter().zip(profiles) {
            let history = &readback["storage"]["repeatable_read_history"];
            assert_eq!(history["per_family_limit_bytes"], 4096);
            assert_eq!(history["aggregate_limit_bytes"], expected);
        }
    }

    #[test]
    fn should_reject_an_invalid_explicit_aggregate_history_limit() {
        // Arrange
        let invalid = ["", "not-a-number", "-1", "999999999999999999999999999"];

        // Act
        let outcomes = invalid.map(|value| {
            CassieRuntimeConfig::from_env_reader(|key| (key == AGGREGATE).then(|| value.to_owned()))
        });

        // Assert
        for result in outcomes {
            assert!(result
                .expect_err("invalid explicit history limit must be refused")
                .to_string()
                .contains(AGGREGATE));
        }
    }

    #[test]
    fn should_report_aggregate_history_charges_across_snapshot_retirement() {
        // Arrange
        let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default())
            .expect("configured engine");
        cassie.startup().expect("start configured engine");
        let owner = cassie.create_session("root", Some("postgres".to_owned()));
        let execute = |sql| {
            cassie
                .execute_sql(&owner, sql, vec![])
                .expect("history query")
        };
        let readback = || {
            let metrics = cassie.metrics();
            let history = &metrics["storage"]["repeatable_read_history"];
            ["aggregate_current_bytes", "aggregate_peak_bytes"]
                .map(|key| history[key].as_u64().expect("accounted history bytes"))
        };
        execute("CREATE TABLE history_status_rows (id INT)");

        // Act
        let [before, _] = readback();
        execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ WRITE");
        execute("SELECT COUNT(*) FROM history_status_rows");
        let [captured, peak] = readback();
        execute("ROLLBACK");
        let [retired, retained_peak] = readback();

        // Assert
        assert!(captured > before);
        assert!(retired < captured);
        assert!(peak >= captured);
        assert_eq!(retained_peak, peak);
    }
}

#[cfg(test)]
#[path = "limits/sort_spill_tests.rs"]
mod sort_spill_tests;

#[cfg(test)]
#[path = "limits/default_tests.rs"]
mod default_tests;
