//! Opt-in grouped reuse experiment on the unchanged seed-42 sales workload.
//! The producer is separate from both consumer timings and from parity.

use std::collections::BTreeMap;
use std::time::Instant;

use cassie::types::Value;
use cassie_core::request::RequestMemory;
use cassie_runtime::QueryResult;
use serde_json::json;

use super::{
    checked_request_with_memory, percentiles, work, Database, Query, Settings, Workload, FIXTURES,
    FIXTURE_SHA256,
};

const PRODUCER: &str = "SELECT d.month_id, s.region_id, SUM(s.net_cents), COUNT(*) \
    FROM sales_line AS s JOIN sales_calendar AS d ON d.day_id = s.day_id \
    GROUP BY d.month_id, s.region_id";
type Groups = BTreeMap<(i64, i64), (i64, i64)>;

/// Independently fold the raw fixture. Calendar membership comes from the
/// supplied dimension, with no assumptions about the encoding of day IDs.
fn expected_groups() -> Groups {
    let fixtures: serde_json::Value = serde_json::from_slice(FIXTURES).expect("fixture");
    let sales = fixtures
        .as_array()
        .expect("workloads")
        .iter()
        .find(|w| w["name"] == "sales")
        .expect("sales");
    let tables = sales["tables"].as_array().expect("sales tables");
    let rows = |name: &str| {
        tables.iter().find(|t| t["name"] == name).expect("table")["rows"]
            .as_array()
            .expect("fixture rows")
    };
    let mut months = BTreeMap::new();
    for row in rows("sales_calendar") {
        let day = row[0].as_i64().expect("day ID");
        let month = row[2].as_i64().expect("month ID");
        assert!(months.insert(day, month).is_none());
    }
    let mut expected = Groups::new();
    for row in rows("sales_line") {
        let month = months[&row[1].as_i64().expect("day ID")];
        let region = row[2].as_i64().expect("region ID");
        let (sum, count) = expected.entry((month, region)).or_default();
        *sum = sum
            .checked_add(row[7].as_i64().expect("net cents"))
            .expect("sum");
        *count += 1;
    }
    expected
}

fn check_producer(result: &QueryResult, expected: &Groups) {
    assert_eq!(result.row_count(), expected.len());
    let mut seen = Groups::new();
    for row in result.rows() {
        let [Value::Int64(month), Value::Int64(region), Value::Int64(sum), Value::Int64(count)] =
            row.as_slice()
        else {
            panic!("unexpected producer row {row:?}");
        };
        assert!(seen.insert((*month, *region), (*sum, *count)).is_none());
    }
    assert_eq!(&seen, expected);
}

fn produce(db: &Database, expected: &Groups, enabled: bool) -> RequestMemory {
    assert_eq!(db.cassie.partial_group_observations(), (0, 0, 0));
    if enabled {
        db.cassie.enable_partial_groups_for_diagnostics();
    }
    let before = db.cassie.runtime().snapshot();
    let start = Instant::now();
    let (result, memory) = db.request(PRODUCER);
    let elapsed = start.elapsed().as_nanos();
    let after = db.cassie.runtime().snapshot();
    check_producer(&result, expected);
    let result_bytes = result.admission().bytes();
    drop(result);
    // An enabled capture can own physical bytes until the entry is retired.
    let resident = db.cassie.partial_group_bytes();
    assert_eq!(resident > 0, enabled);
    assert!(memory.current_bytes() >= resident);
    let work = work::delta(&before, &after, &memory, result_bytes).expect("producer work");
    let observations = db.cassie.partial_group_observations();
    let groups = if enabled { expected.len() } else { 0 };
    assert_eq!(observations, (u64::from(enabled), 0, groups));
    println!(
        "{}",
        json!({
            "event": "partial_group_build", "enabled": enabled, "sql": PRODUCER,
            "verified_groups": expected.len(), "observations": observations,
            "elapsed_ns": elapsed, "work": work,
            "resident_bytes": resident,
            "live_request_bytes": memory.current_bytes(),
        })
    );
    memory
}

fn consume(
    db: &Database,
    query: &Query,
    enabled: bool,
) -> (u128, serde_json::Value, RequestMemory) {
    let (published, hits, groups) = db.cassie.partial_group_observations();
    let receipt = checked_request_with_memory(db, query);
    assert_eq!(
        db.cassie.partial_group_observations(),
        (published, hits + u64::from(enabled), groups),
        "unexpected reuse for {}",
        query.name
    );
    receipt
}

fn compare(arms: [&Database; 2], query: &Query, settings: &Settings) -> [RequestMemory; 2] {
    let first = [0, 1].map(|i| consume(arms[i], query, i == 1));
    let mut samples = [Vec::new(), Vec::new()];
    let mut last = [serde_json::Value::Null, serde_json::Value::Null];
    let rounds = settings
        .warmups
        .checked_add(settings.samples)
        .expect("round count");
    for round in 0..rounds {
        let start = round % 2;
        for i in [start, 1 - start] {
            let (elapsed, work, memory) = consume(arms[i], query, i == 1);
            assert_eq!(memory.current_bytes(), 0, "repeated {}", query.name);
            if round >= settings.warmups {
                samples[i].push(elapsed);
                last[i] = work;
            }
        }
    }
    for i in 0..arms.len() {
        let (p50, p95) = percentiles(&samples[i]);
        println!(
            "{}",
            json!({
                "event": "partial_group_consumer", "enabled": i == 1, "query": query.name,
                "sql": query.sql, "first_ns": first[i].0, "first_work": first[i].1,
                "samples_ns": samples[i], "p50_ns": p50, "p95_ns": p95, "repeat_work": last[i],
                "observations": arms[i].cassie.partial_group_observations(),
            })
        );
    }
    // The first consumer can retain an ordinary dimension even when the
    // partial aggregate is disabled. Keep its tracker through shutdown.
    first.map(|(_, _, memory)| memory)
}

pub(super) fn run(workloads: &[Workload], settings: &Settings) {
    assert!(
        settings.storage_mode == "memory"
            && !settings.pgwire
            && !settings.observe
            && settings.profile.is_none()
            && settings.filter.is_none(),
        "partial groups require an unfiltered embedded memory run"
    );
    let sales = workloads.iter().find(|w| w.name == "sales").expect("sales");
    let expected = expected_groups();
    let shared = settings
        .budget_bytes
        .checked_mul(4)
        .and_then(std::num::NonZeroUsize::new)
        .expect("shared budget");
    let arms = [false, true].map(|_| {
        Database::seed_with_shared_budget(
            sales,
            &settings.storage_mode,
            settings.budget_bytes,
            Some(shared),
        )
    });
    println!(
        "{}",
        json!({
            "event": "partial_group_profile", "fixture_sha256": FIXTURE_SHA256,
            "result_cache": "disabled", "budget_bytes": settings.budget_bytes,
            "shared_budget_bytes": shared.get(),
            "warmups": settings.warmups, "samples": settings.samples,
        })
    );
    let producers = [0, 1].map(|i| {
        let db = &arms[i];
        assert!(db.cassie.runtime().limits().lane_cache_max_bytes > 0);
        produce(db, &expected, i == 1)
    });
    let consumers = ["regional_quarter_rollup", "monthly_sales_trend"].map(|name| {
        let query = sales
            .queries
            .iter()
            .find(|q| q.name == name)
            .expect("consumer");
        compare([&arms[0], &arms[1]], query, settings)
    });
    let live = producers.each_ref().map(RequestMemory::current_bytes);
    let resident = arms[1].cassie.partial_group_bytes();
    assert!(resident > 0);
    arms[1].cassie.retire_partial_groups_for_diagnostics();
    let after_eviction = producers.each_ref().map(RequestMemory::current_bytes);
    assert_eq!(live[1].checked_sub(after_eviction[1]), Some(resident));
    assert_eq!(arms[1].cassie.partial_group_bytes(), 0);
    assert_eq!(arms[1].cassie.partial_group_observations().2, 0);
    let consumer_live = consumers
        .each_ref()
        .map(|pair| pair.each_ref().map(RequestMemory::current_bytes));
    drop(arms);
    let retired = producers.each_ref().map(RequestMemory::current_bytes);
    assert_eq!(retired, [0, 0]);
    let consumer_retired = consumers
        .each_ref()
        .map(|pair| pair.each_ref().map(RequestMemory::current_bytes));
    assert_eq!(consumer_retired, [[0, 0]; 2]);
    println!(
        "{}",
        json!({
            "event": "partial_group_retirement", "live_request_bytes": live,
            "resident_bytes": resident, "after_eviction_bytes": after_eviction,
            "retired_request_bytes": retired,
            "first_consumer_live_bytes": consumer_live,
            "first_consumer_retired_bytes": consumer_retired,
        })
    );
}
