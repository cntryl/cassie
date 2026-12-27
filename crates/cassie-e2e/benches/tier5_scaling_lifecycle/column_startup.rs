//! Refs #2041. Hold row width and segment size fixed across a 100x change
//! in the number of segments. Keep the manifest size outside the workspace.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use serde_json::{json, Value};

use super::{base_evidence, fixture_dir::FixtureDir, selected_case, stress, workloads};

const SCALES: [(&str, usize); 2] = [("1k", 1_000), ("100k", 100_000)];
const WORKLOAD: &str = "startup_column_validation";

pub(super) fn enabled(runner: &stress::CassieStressRunner) -> bool {
    SCALES
        .into_iter()
        .any(|(scale, rows)| selected_case(runner, WORKLOAD, scale, rows).is_some())
}

pub(super) fn measure(runtime: &tokio::runtime::Runtime, runner: &mut stress::CassieStressRunner) {
    let mut previous_peak = None;
    for (scale, rows) in SCALES {
        let Some(case) = selected_case(runner, WORKLOAD, scale, rows) else {
            continue;
        };
        let started = Instant::now();
        let context = runtime
            .block_on(workloads::empty_disk_context_with_temp_budget(
                &format!("column-startup-{scale}"),
                rows,
                workloads::ANALYTICAL_BENCHMARK_QUERY_MEMORY_BYTES,
            ))
            .expect("create a local column validation fixture");
        let path = context.data_dir.clone();
        let _guard = FixtureDir::new(path.clone());
        seed(&context, rows);
        context.cassie.shutdown();
        drop(context);
        let setup_time = started.elapsed().as_nanos().to_string();
        let evidence = Arc::new(Mutex::new(Value::Null));
        let snapshot = Arc::clone(&evidence);
        let case = base_evidence(case, &setup_time)
            .metadata("segment_size", "100")
            .runtime_evidence(move || snapshot.lock().unwrap().clone());
        runner.measure_batch(case, 1, || {
            let mut config = CassieRuntimeConfig::from_env().expect("startup config");
            config.limits.query_memory_budget_bytes =
                workloads::ANALYTICAL_BENCHMARK_QUERY_MEMORY_BYTES;
            let cassie = Cassie::new_with_data_dir_and_config(&path, config).unwrap();
            cassie.startup().expect("reopen the heap column index");
            let metrics = cassie.metrics();
            let columns = &metrics["column_batches"];
            let audit = &columns["startup_validation"];
            assert_eq!(columns["full_rebuilds"], 0);
            assert_eq!(audit["rows_checked"], rows);
            assert_eq!(audit["segments_checked"], rows / 100);
            assert_eq!(audit["peak_segment_rows"], 100);
            assert_eq!(audit["peak_source_rows"], 1);
            let peak = audit["workspace_peak_bytes"].as_u64().unwrap();
            assert!(peak > 0);
            if let Some(prior) = previous_peak {
                assert_eq!(peak, prior, "fixed-width validation workspace grew");
            }
            previous_peak = Some(peak);
            *evidence.lock().unwrap() = metrics;
            cassie.shutdown();
            rows
        });
        eprintln!(
            "column startup {rows} rows {}",
            evidence.lock().unwrap()["column_batches"]["startup_validation"]
        );
    }
}

fn seed(context: &workloads::BenchContext, rows: usize) {
    let execute = |sql: &str| {
        context
            .cassie
            .execute_sql(&context.session, sql, vec![])
            .unwrap();
    };
    execute("CREATE TABLE validated (v TEXT NOT NULL)");
    for batch in workloads::bench_document_write_batch_ranges(rows) {
        let documents = batch
            .map(|position| (Some(format!("row-{position:08}")), json!({"v": "sample"})))
            .collect();
        context
            .cassie
            .midge
            .put_documents("validated", documents)
            .unwrap();
    }
    execute("CREATE INDEX validated_v ON validated USING column (v) WITH (segment_size = 100)");
}
