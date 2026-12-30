//! #1875 raw heap lanes and opt-in finished heap inputs on identical data.

use std::env;
use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::time::Instant;

use cassie::app::CassieSession;
use cassie_runtime::cache::ExecutionMode;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::subscriber::{with_default, NoSubscriber};

use super::application_fixture::{sha256, Database, Query, Workload};
use super::committed_fixture::{workloads, FIXTURE_SHA256};

const BUDGET: usize = 64 * 1024 * 1024;
const FINISHED_CAP: u64 = 8 * 1024 * 1024;
const TRIALS: usize = 3;
const WARM_PAIRS: usize = 20;

struct Control {
    filter: &'static str,
    name: &'static str,
    rows: u64,
    update: &'static str,
    expected: &'static [i64],
    expected_after_write: &'static [i64],
}

const CONTROLS: [Control; 2] = [
    Control {
        filter: "sales/quarter_fact_scan",
        name: "quarter_fact_scan",
        rows: 12_000,
        update: "UPDATE sales_line SET net_cents = net_cents + 7 WHERE id = 25",
        expected: &[53_543_635, 2_994],
        expected_after_write: &[53_543_642, 2_994],
    },
    Control {
        filter: "accounting/large_posting_totals",
        name: "large_posting_totals",
        rows: 2_148,
        update: "UPDATE gl_posting SET debit_cents = debit_cents + 7 WHERE journal_id = 1 AND line_no = 1",
        expected: &[858, 13_933_827, 13_940_999],
        expected_after_write: &[858, 13_933_834, 13_940_999],
    },
];

pub(super) fn run() {
    let directory =
        PathBuf::from(env::var_os("STRESS_OUTPUT_DIR").expect("hosted output directory"));
    std::fs::create_dir_all(&directory).expect("create hosted output directory");
    let mut output = BufWriter::new(
        File::create(directory.join("tier3-finished-heap-inputs.jsonl"))
            .expect("open #1875 receipt"),
    );
    let executable = env::current_exe().expect("diagnostic executable");
    emit(
        &mut output,
        &json!({
            "event": "provenance", "issue": 1875,
            "source_sha": env::var("GITHUB_SHA").expect("hosted source revision"),
            "run_id": env::var("CASSIE_BENCH_RUN_ID").expect("hosted run identity"),
            "executable_sha256": sha256(&std::fs::read(executable).expect("read diagnostic executable")),
            "arch": env::consts::ARCH, "os": env::consts::OS,
            "runner_image": env::var("ImageOS").ok(), "runner_image_version": env::var("ImageVersion").ok(),
            "fixture_sha256": FIXTURE_SHA256, "seed": 42, "scale": 1, "midge_version": "0.11.10",
            "per_query_bytes": BUDGET, "shared_query_bytes": BUDGET, "finished_cap_bytes": FINISHED_CAP,
            "decoded_lane_cache_bytes": 0, "result_cache": "disabled", "storage_mode": "memory",
            "trials": TRIALS, "warm_pairs_per_trial": WARM_PAIRS,
            "timed_scope": "one ordinary embedded SQL request; oracle and observation outside timing",
            "timed_private_trace": false, "timed_statement_read_counters": false,
        }),
    );
    with_default(NoSubscriber::default(), || {
        for control in &CONTROLS {
            let selected = workloads(Some(control.filter));
            let [workload] = selected.as_slice() else {
                panic!("one fixed workload")
            };
            let [query] = workload.queries.as_slice() else {
                panic!("one fixed query")
            };
            assert_eq!(query.name, control.name);
            let expected_text = control
                .expected
                .iter()
                .map(|value| Some(value.to_string()))
                .collect();
            query
                .verify_text(&[expected_text])
                .expect("receipt agrees with committed oracle");
            emit(
                &mut output,
                &json!({
                    "event": "query", "query": query.name, "sql": query.sql,
                    "expected": [control.expected], "source_rows": control.rows,
                    "updated_expected": [control.expected_after_write], "update": control.update,
                }),
            );
            for trial in 0..TRIALS {
                measure_trial(workload, query, trial, &mut output);
            }
            witness(workload, query, control, &mut output);
        }
    });
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Arm {
    Raw,
    Finished,
}

impl Arm {
    const BOTH: [Self; 2] = [Self::Raw, Self::Finished];

    fn seed(self, workload: &Workload) -> Database {
        let db = Database::seed_with_shared_budget(
            workload,
            "memory",
            BUDGET,
            NonZeroUsize::new(BUDGET),
        );
        db.cassie.midge.configure_lane_cache_budget(0);
        if matches!(self, Self::Finished) {
            db.cassie.enable_finished_heap_inputs_for_diagnostics();
        }
        let initial = Snapshot::capture(&db);
        assert_eq!(initial.finished.max_bytes, FINISHED_CAP);
        assert_eq!(
            initial.finished.retained_bytes, 0,
            "no selected SQL before observation"
        );
        assert_eq!(db.cassie.midge.native_memory_configuration().mode, "memory");
        db
    }
}

#[derive(Deserialize, Serialize)]
struct Finished {
    max_bytes: u64,
    retained_bytes: u64,
    peak_bytes: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
}

#[derive(Serialize)]
struct Snapshot {
    finished: Finished,
    shared_current_bytes: u64,
    shared_peak_bytes: u64,
    adapter_scan_entries: u64,
    adapter_scan_opens: u64,
}

impl Snapshot {
    fn capture(db: &Database) -> Self {
        let metrics = db.cassie.metrics();
        assert_eq!(metrics["execution_result_cache"]["hits"], 0);
        assert_eq!(metrics["execution_result_cache"]["entries"], 0);
        let query = &metrics["query"];
        assert_eq!(query["shared_memory_budget_bytes"], BUDGET);
        let lane = db.cassie.midge.lane_cache_metrics();
        assert_eq!(
            (lane.max_bytes, lane.hits, lane.bytes, lane.entries),
            (0, 0, 0, 0)
        );
        let shared = |key: &str| query[key].as_u64().expect("shared memory metric");
        Self {
            finished: serde_json::from_value(metrics["finished_inputs"].clone())
                .expect("finished-cache metrics"),
            shared_current_bytes: shared("shared_current_accounted_memory_bytes"),
            shared_peak_bytes: shared("shared_peak_accounted_memory_bytes"),
            adapter_scan_entries: db.cassie.midge.query_scan_entries_for_diagnostics(),
            adapter_scan_opens: db.cassie.midge.query_scans_opened_for_diagnostics(),
        }
    }

    fn work_since(&self, before: &Self) -> Value {
        json!({
            "adapter_scan_entries": self.adapter_scan_entries - before.adapter_scan_entries,
            "adapter_scan_opens": self.adapter_scan_opens - before.adapter_scan_opens,
            "finished_hits": self.finished.hits - before.finished.hits,
            "finished_misses": self.finished.misses - before.finished.misses,
            "finished_evictions": self.finished.evictions - before.finished.evictions,
        })
    }

    fn replayed_since(&self, before: &Self) -> bool {
        self.finished.hits > before.finished.hits
            && self.adapter_scan_entries == before.adapter_scan_entries
            && self.adapter_scan_opens == before.adapter_scan_opens
    }
}

fn measure_trial(workload: &Workload, query: &Query, trial: usize, stream: &mut BufWriter<File>) {
    let [raw, finished] = Arm::BOTH.map(|arm| arm.seed(workload));
    let mut run_pair = |phase: &str, index: usize| {
        let mut order = [(Arm::Raw, &raw), (Arm::Finished, &finished)];
        if !(index + trial).is_multiple_of(2) {
            order.reverse();
        }
        let samples = order.map(|(arm, db)| timed_read(db, query, arm));
        emit(
            stream,
            &json!({
                "event": "timed_pair", "query": query.name, "trial": trial,
                "intended_phase": phase, "sample": index, "execution_order": order.map(|(arm, _)| arm),
                "samples": samples,
            }),
        );
    };
    run_pair("cold_observation", 0);
    run_pair("first_complete_capture", 1);
    for index in 2..WARM_PAIRS + 2 {
        run_pair("warm_replay", index);
    }
}

fn timed_read(db: &Database, query: &Query, arm: Arm) -> Value {
    let before = Snapshot::capture(db);
    let started = Instant::now();
    let (result, memory) = db.request(&query.sql);
    let elapsed = started.elapsed();
    query.verify(&result).expect("exact benchmark answer");
    drop(result);
    let after = Snapshot::capture(db);
    json!({
        "arm": arm, "duration_ns": u64::try_from(elapsed.as_nanos()).expect("duration fits u64"),
        "observed_replay": after.replayed_since(&before), "work": after.work_since(&before),
        "request_peak_bytes": memory.peak_bytes(), "request_bytes_after_result_drop": memory.current_bytes(),
        "after": after,
    })
}

fn witness(workload: &Workload, query: &Query, control: &Control, stream: &mut BufWriter<File>) {
    for arm in Arm::BOTH {
        let db = arm.seed(workload);
        for phase in ["cold_observation", "first_complete_capture", "warm_replay"] {
            let record = observe(&db, db.session(), query, query);
            emit_work(stream, arm, query, phase, &record);
            if matches!(arm, Arm::Raw) {
                assert_eq!(record["work"]["adapter_scan_entries"], control.rows);
                assert!(record["typed"]["heap_lane_batches"]
                    .as_u64()
                    .is_some_and(|batches| batches > 0));
                assert_eq!(record["typed"]["replay_batches"], 0);
            }
        }
        snapshot_witness(&db, arm, query, control, stream);
    }
}

fn observe(db: &Database, session: &CassieSession, query: &Query, answer: &Query) -> Value {
    let before = Snapshot::capture(db);
    let controls = db.cassie.runtime().query_controls(Instant::now());
    controls.statement_work().observe_source_reads();
    let result = db
        .cassie
        .execute_sql_with_controls(
            session,
            &query.sql,
            vec![],
            ExecutionMode::SimpleQuery,
            &controls,
        )
        .expect("observed SQL request");
    answer.verify(&result).expect("exact observed answer");
    drop(result);
    let reads = controls.statement_work().read_counts();
    let typed = reads.typed_work();
    let after = Snapshot::capture(db);
    let replayed = typed.is_some_and(|work| work.replay_batches > 0);
    let outcome = if replayed && after.replayed_since(&before) {
        "typed_replay"
    } else if replayed {
        "mixed_typed_replay"
    } else if after.finished.misses > before.finished.misses {
        "lookup_miss"
    } else {
        "no_finished_replay_observed"
    };
    json!({
        "observed_replay": replayed, "outcome": outcome,
        "work": after.work_since(&before), "finished_before": before.finished, "after": after,
        "typed": typed, "typed_aggregate": reads.typed_aggregate, "typed_decline": reads.typed_decline_reason(),
        "statement_source_read": reads.source(), "statement_data_reads": controls.statement_work().counts().data_reads,
        "request_peak_bytes": controls.peak_query_memory_bytes(),
        "request_bytes_after_result_drop": controls.current_query_memory_bytes(),
    })
}

fn snapshot_witness(
    db: &Database,
    arm: Arm,
    query: &Query,
    control: &Control,
    stream: &mut BufWriter<File>,
) {
    let edited: Query = serde_json::from_value(json!({
        "name": query.name, "sql": query.sql, "expected": [control.expected_after_write],
    }))
    .expect("exact updated answer fixture");
    let writer = session(db);
    command(db, &writer, "BEGIN");
    update(db, &writer, control.update);
    let staged = observe(db, &writer, query, &edited);
    emit_work(stream, arm, query, "writer_staged", &staged);
    assert_eq!(
        staged["observed_replay"], false,
        "staged rows bypass retained inputs"
    );
    let outside = observe(db, db.session(), query, query);
    emit_work(stream, arm, query, "outside_staged_write", &outside);
    command(db, &writer, "ROLLBACK");
    let rolled_back = observe(db, &writer, query, query);
    emit_work(stream, arm, query, "after_rollback", &rolled_back);

    let reader = session(db);
    command(
        db,
        &reader,
        "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY",
    );
    let pinned = observe(db, &reader, query, query);
    emit_work(stream, arm, query, "old_snapshot_before_commit", &pinned);
    command(db, &writer, "BEGIN");
    update(db, &writer, control.update);
    command(db, &writer, "COMMIT");
    let old = observe(db, &reader, query, query);
    emit_work(stream, arm, query, "old_snapshot_after_commit", &old);
    for phase in [
        "fresh_version_lookup",
        "fresh_version_recapture",
        "fresh_version_repeat",
    ] {
        let fresh = observe(db, db.session(), query, &edited);
        emit_work(stream, arm, query, phase, &fresh);
    }
    let old = observe(db, &reader, query, query);
    emit_work(
        stream,
        arm,
        query,
        "old_snapshot_after_fresh_replacement_attempt",
        &old,
    );
    command(db, &reader, "ROLLBACK");
}

fn session(db: &Database) -> CassieSession {
    let session = db.cassie.create_session("root", None);
    command(db, &session, &format!("SET search_path TO {}", db.schema()));
    session
}

fn update(db: &Database, session: &CassieSession, sql: &str) {
    let result = db
        .cassie
        .execute_sql(session, sql, vec![])
        .expect("one witness update");
    assert_eq!(result.affected_rows(), 1);
}

fn command(db: &Database, session: &CassieSession, sql: &str) {
    db.cassie
        .execute_sql(session, sql, vec![])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

fn emit_work(stream: &mut BufWriter<File>, arm: Arm, query: &Query, phase: &str, work: &Value) {
    let fresh_version_lookup_missed = (phase == "fresh_version_lookup").then(|| {
        work["work"]["finished_misses"]
            .as_u64()
            .expect("lookup misses")
            > 0
    });
    emit(
        stream,
        &json!({
            "event": "untimed_request", "arm": arm, "query": query.name, "phase": phase,
            "fresh_version_lookup_missed": fresh_version_lookup_missed, "receipt": work,
        }),
    );
}

fn emit(stream: &mut BufWriter<File>, receipt: &Value) {
    serde_json::to_writer(&mut *stream, receipt).expect("write #1875 receipt");
    writeln!(stream).expect("finish receipt record");
    stream.flush().expect("retain #1875 receipt");
}
