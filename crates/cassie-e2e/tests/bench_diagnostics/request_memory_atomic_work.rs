//! Hosted #2098 baseline for one checked, materialized `RowStore` read.

use std::io::{self, Write as _};
use std::num::NonZeroUsize;

use cassie::app::{Cassie, CassieSession};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::types::Value;
use cassie_core::request::memory_observation::{self, Observation};
use cassie_runtime::controls::QueryCancellationHandle;
use serde::Serialize;
use serde_json::json;

// One row beyond the 256-entry RowStore scan page bound.
const ROWS: i64 = 257;
const LOCAL_BUDGET: usize = 8 * 1024 * 1024;
const SHARED_BUDGET: usize = 16 * 1024 * 1024;
const READ_SQL: &str = "SELECT id, body FROM request_charge_rows";

/// Refs #2098
#[test]
fn should_count_request_memory_operations_on_a_heap_read() {
    // Arrange
    let expected = (1..=ROWS)
        .map(|id| vec![Value::Int64(id), Value::Json(json!({"row": id}))])
        .collect::<Vec<_>>();
    let shared_budget = NonZeroUsize::new(SHARED_BUDGET);

    // Act
    let standalone = observe(None, &expected);
    let shared = observe(shared_budget, &expected);

    // Assert
    assert_eq!(standalone.shared_budget_bytes, None);
    assert_eq!(
        shared.shared_budget_bytes,
        Some(u64::try_from(SHARED_BUDGET).expect("fixture budget fits"))
    );
    assert_eq!(standalone.linked_operations, 0);
    assert!(shared.linked_operations > 0);
    for witness in [&standalone, &shared] {
        assert!(witness.exact_rows, "all committed JSONB rows");
        assert_eq!(
            witness.scan_entries,
            u64::try_from(ROWS).expect("row count")
        );
        assert!(witness.scan_opens >= 2, "scan reached the next heap page");
        assert!(witness.retained_result_bytes > 0, "result owned a lease");
        assert!(witness.root_operations > 0);
        // Before charges were grouped, a row took 67 operations on its request
        // tracker, and 152 with a shared budget.
        let per_row = witness.total_operations / u64::try_from(ROWS).expect("row count");
        let limit = if witness.shared_budget_bytes.is_some() {
            54
        } else {
            23
        };
        assert!(per_row <= limit, "{per_row} memory operations per row");
        assert_eq!(witness.local_bytes_after_drop, 0);
        assert_eq!(witness.shared_bytes_after_drop, 0);
        assert_eq!(witness.result_cache_hits, 0);
    }
    let receipt = json!({
        "event": "request_memory_atomic_baseline", "issue": 2098,
        "source_sha": std::env::var("GITHUB_SHA").ok(),
        "arch": std::env::consts::ARCH,
        "query": READ_SQL, "expected_rows": ROWS, "local_budget_bytes": LOCAL_BUDGET,
        "execution_workers": 1, "result_cache": "disabled", "lane_cache_bytes": 0,
        "scope": "one warm embedded request on the caller thread through result drop",
        "operation_unit": "one executed request tracker atomic operation; weak CAS outcomes counted separately",
        "standalone": standalone, "shared": shared,
    });
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, &receipt).expect("write hosted request memory receipt");
    writeln!(stdout).expect("finish hosted request memory receipt");
}

#[derive(Serialize)]
struct Witness {
    exact_rows: bool,
    scan_entries: u64,
    scan_opens: u64,
    retained_result_bytes: usize,
    local_bytes_after_drop: usize,
    shared_budget_bytes: Option<u64>,
    shared_bytes_after_drop: u64,
    result_cache_hits: u64,
    total_operations: u64,
    root_operations: u64,
    linked_operations: u64,
    operations: Observation,
}

fn observe(shared: Option<NonZeroUsize>, expected: &[Vec<Value>]) -> Witness {
    let (cassie, session) = seed(shared);
    drop(
        cassie
            .execute_sql(&session, READ_SQL, vec![])
            .expect("warm plain read"),
    );
    let before_entries = cassie.midge.query_scan_entries_for_diagnostics();
    let before_opens = cassie.midge.query_scans_opened_for_diagnostics();
    let ((exact_rows, retained_result_bytes, memory), operations) =
        memory_observation::measure(|| {
            let (result, memory) = cassie
                .execute_sql_with_cancellation_converted(
                    &session,
                    READ_SQL,
                    vec![],
                    &QueryCancellationHandle::new(),
                    |result, controls| Ok((result, controls.request_memory().clone())),
                )
                .expect("read materialized heap projection");
            let retained_result_bytes = result.admission().bytes();
            let mut ordered = result.rows().iter().collect::<Vec<_>>();
            ordered.sort_unstable_by_key(|row| row.first().and_then(Value::as_i64));
            let exact_rows = ordered.into_iter().eq(expected);
            drop(result);
            (exact_rows, retained_result_bytes, memory)
        });
    let (root_operations, linked_operations) = operations.split_totals();
    let snapshot = cassie.runtime().snapshot();
    let witness = Witness {
        exact_rows,
        scan_entries: cassie.midge.query_scan_entries_for_diagnostics() - before_entries,
        scan_opens: cassie.midge.query_scans_opened_for_diagnostics() - before_opens,
        retained_result_bytes,
        local_bytes_after_drop: memory.current_bytes(),
        shared_budget_bytes: snapshot.query.shared_memory_budget_bytes,
        shared_bytes_after_drop: snapshot.query.shared_current_accounted_memory_bytes,
        result_cache_hits: snapshot.execution_result_cache.hits,
        total_operations: operations.total(),
        root_operations,
        linked_operations,
        operations,
    };
    cassie.shutdown();
    witness
}

fn seed(shared: Option<NonZeroUsize>) -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = LOCAL_BUDGET;
    config.limits.shared_query_memory_budget_bytes = shared;
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    config.limits.parallel_scan_workers = 1;
    config.limits.parallel_aggregation_workers = 1;
    config.limits.max_query_workers = 1;
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory-backed test fixture");
    cassie.startup().expect("start fixture");
    cassie.midge.configure_lane_cache_budget(0);
    let session = cassie.create_session("root", None);
    cassie.execute_sql(
        &session,
        "CREATE TABLE request_charge_rows (id INTEGER PRIMARY KEY, body JSONB NOT NULL) USING heap",
        vec![],
    ).expect("create RowStore fixture");
    let tuples = (1..=ROWS)
        .map(|id| format!("({id},'{{\"row\":{id}}}'::jsonb)"))
        .collect::<Vec<_>>()
        .join(",");
    cassie
        .execute_sql(
            &session,
            &format!("INSERT INTO request_charge_rows VALUES {tuples}"),
            vec![],
        )
        .expect("seed committed rows");
    (cassie, session)
}
