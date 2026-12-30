//! Matched sequential RowStore transport through the embedded and simple-wire clients.

use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::path::PathBuf;
use std::time::Instant;

use serde::Serialize;
use serde_json::{json, Value};

#[path = "rowstore_transport_pair/allocations.rs"]
mod allocations;
#[path = "../tier3_application_queries/fixture.rs"]
mod fixture;
#[path = "../support/fixture_dir.rs"]
mod fixture_dir;
#[path = "../support/pgwire_listener.rs"]
mod pgwire_listener;
#[path = "rowstore_transport_pair/trace.rs"]
mod trace;
#[path = "../tier3_application_queries/wire.rs"]
mod wire;

use fixture::{Database, Query};
use wire::Wire;

const FIXTURES: &[u8] = include_bytes!("../tier3_application_queries/fixtures.json");
const FIXTURE_SHA256: &str = "449eb8635375e972eb5441dd6a00e48678f58e836d10a1ebb6f63c262b64c228";
const QUERY_BYTES: usize = 64 * 1024 * 1024;
const WARM_PAIRS: usize = 4;
const MEASURED_PAIRS: usize = 20;
const CONTROLS: [Control; 2] = [
    Control {
        workload: "sales",
        query: "quarter_fact_scan",
        source_rows: 12_000,
        selected_rows: 2_994,
    },
    Control {
        workload: "accounting",
        query: "large_posting_totals",
        source_rows: 2_148,
        selected_rows: 858,
    },
];

#[derive(Clone, Copy)]
struct Control {
    workload: &'static str,
    query: &'static str,
    source_rows: u64,
    selected_rows: u64,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Transport {
    Lanes,
    Documents,
}

impl Transport {
    fn name(self) -> &'static str {
        match self {
            Self::Lanes => "lanes",
            Self::Documents => "documents",
        }
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Client {
    Embedded,
    PgwireSimple,
}

const TRANSPORTS: [Transport; 2] = [Transport::Lanes, Transport::Documents];
const CLIENTS: [Client; 2] = [Client::Embedded, Client::PgwireSimple];

struct Case {
    wire: Wire,
    db: Database,
    query: Query,
    control: Control,
    expected: Value,
}

impl Case {
    fn seed(workloads: &[Value], control: Control) -> Self {
        let original = workloads
            .iter()
            .find(|workload| workload["name"] == control.workload)
            .expect("committed workload");
        let oracle = original["queries"]
            .as_array()
            .expect("committed queries")
            .iter()
            .find(|query| query["name"] == control.query)
            .expect("committed control");
        let expected = oracle["expected"].clone();
        let workload = serde_json::from_value(original.clone()).expect("typed workload fixture");
        let exact = format!("{}/{}", control.workload, control.query);
        let mut chosen = fixture::select(vec![workload], Some(&exact)).expect("named control");
        assert_eq!(chosen.len(), 1);
        let mut workload = chosen.pop().expect("one workload");
        assert_eq!(workload.queries.len(), 1);
        let query = workload.queries.pop().expect("one query");
        assert_eq!(query.name, control.query);
        let db = Database::seed(&workload, "memory", QUERY_BYTES);
        db.cassie.midge.configure_lane_cache_budget(0);
        let wire = Wire::start(&db);
        Self {
            wire,
            db,
            query,
            control,
            expected,
        }
    }

    fn select(&self, transport: Transport) {
        self.db
            .cassie
            .midge
            .set_sequential_lanes_enabled_for_test(matches!(transport, Transport::Lanes));
    }

    fn checked_request(&self, client: Client, transport: Transport) -> u64 {
        self.select(transport);
        let elapsed = match client {
            Client::Embedded => {
                let started = Instant::now();
                let (result, _) = self.db.request(&self.query.sql);
                let elapsed = started.elapsed().as_nanos();
                self.query.verify(&result).expect("exact embedded result");
                elapsed
            }
            Client::PgwireSimple => self.wire.request(&self.query),
        };
        u64::try_from(elapsed).expect("one sample fits in nanoseconds")
    }

    fn pair(&self, client: Client, documents_first: bool) -> Pair {
        let (lanes_ns, documents_ns) = if documents_first {
            let documents = self.checked_request(client, Transport::Documents);
            let lanes = self.checked_request(client, Transport::Lanes);
            (lanes, documents)
        } else {
            let lanes = self.checked_request(client, Transport::Lanes);
            let documents = self.checked_request(client, Transport::Documents);
            (lanes, documents)
        };
        Pair {
            documents_first,
            lanes_ns,
            documents_ns,
            documents_minus_lanes_ns: i64::try_from(documents_ns).expect("documents duration")
                - i64::try_from(lanes_ns).expect("lane duration"),
        }
    }

    fn scan_counters(&self) -> (u64, u64) {
        let midge = &self.db.cassie.midge;
        (
            midge.query_scan_entries_for_diagnostics(),
            midge.query_scans_opened_for_diagnostics(),
        )
    }

    fn observe(&self, client: Client, transport: Transport, trace: &trace::Capture) -> Value {
        self.select(transport);
        let before = self.scan_counters();
        let (native, events) = trace.capture(|| match client {
            Client::Embedded => {
                let (result, memory, work) = self.db.observed_request(&self.query.sql);
                self.query.verify(&result).expect("exact embedded witness");
                drop(result);
                assert_eq!(memory.current_bytes(), 0, "retained embedded request bytes");
                json!({"peak_request_bytes": memory.peak_bytes(), "data_reads": work.data_reads})
            }
            Client::PgwireSimple => {
                self.wire.request(&self.query);
                Value::Null
            }
        });
        let after = self.scan_counters();
        let work = trace::work(&events, transport.name());
        let complete = work.transport_batches > 0
            && work.other_transport_batches == 0
            && work.transport_rows == self.control.source_rows
            && work.matches_primitive_conversion(transport.name())
            && work.selected_input_rows == self.control.selected_rows
            && work.aggregate_completions == 1;
        json!({
            "phase": "untimed_typed_work", "query": self.query.name, "client": client,
            "transport": transport, "exact_answer": true, "complete": complete,
            "trace_scope": "one serial request across this isolated benchmark process",
            "midge_instance_scan_entries": after.0.checked_sub(before.0).expect("entry delta"),
            "midge_instance_scans_opened": after.1.checked_sub(before.1).expect("scan delta"),
            "engine_request": native, "work": work, "events": events,
        })
    }

    fn plan(&self, transport: Transport) -> Value {
        self.select(transport);
        self.db.explain(&self.query.sql)
    }
}

#[derive(Serialize)]
struct Pair {
    documents_first: bool,
    lanes_ns: u64,
    documents_ns: u64,
    documents_minus_lanes_ns: i64,
}

fn measure(case: &Case, client: Client) -> Vec<Pair> {
    tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
        for warmup in 0..WARM_PAIRS {
            case.pair(client, warmup % 2 != 0);
        }
        (0..MEASURED_PAIRS)
            .map(|index| case.pair(client, index % 2 != 0))
            .collect()
    })
}

fn record(stream: &mut BufWriter<File>, value: &Value) {
    serde_json::to_writer(&mut *stream, value).expect("write RowStore receipt");
    writeln!(stream).expect("finish RowStore receipt line");
    stream.flush().expect("retain RowStore receipt");
}

pub(super) fn run() {
    assert_eq!(fixture::sha256(FIXTURES), FIXTURE_SHA256);
    let dir =
        PathBuf::from(std::env::var_os("STRESS_OUTPUT_DIR").expect("hosted artifact directory"));
    std::fs::create_dir_all(&dir).expect("create RowStore artifact directory");
    let mut stream = BufWriter::new(
        File::create(dir.join("tier3-rowstore-transport-pairs.jsonl"))
            .expect("open RowStore diagnostic receipt"),
    );
    record(
        &mut stream,
        &json!({
            "phase": "provenance", "issue": 1870, "fixture_sha256": FIXTURE_SHA256,
            "fixture_scale": 1, "fixture_seed": 42, "storage": "Midge 0.11.10 memory RowStore",
            "source_sha": std::env::var("GITHUB_SHA").ok(), "run_id": std::env::var("GITHUB_RUN_ID").ok(),
            "run_attempt": std::env::var("GITHUB_RUN_ATTEMPT").ok(),
            "os": std::env::consts::OS, "arch": std::env::consts::ARCH,
            "available_cpus": std::thread::available_parallelism().ok().map(std::num::NonZeroUsize::get),
            "query_budget_bytes": QUERY_BYTES, "engine_batch_demand_rows": 256,
            "result_cache": "disabled", "lane_cache_bytes": 0,
            "warm_pairs": WARM_PAIRS, "measured_pairs": MEASURED_PAIRS, "timed_private_trace": false,
        }),
    );
    let workloads: Vec<Value> = serde_json::from_slice(FIXTURES).expect("committed fixtures");
    let cases = CONTROLS.map(|control| Case::seed(&workloads, control));
    for case in &cases {
        for client in CLIENTS {
            let pairs = measure(case, client);
            record(
                &mut stream,
                &json!({
                    "phase": "timed_pairs", "workload": case.control.workload, "query": case.query.name,
                    "client": client, "expected": case.expected, "exact_answer_every_sample": true,
                    "pairs": pairs,
                }),
            );
        }
    }
    observe(&cases, &mut stream);
}

fn observe(cases: &[Case], stream: &mut BufWriter<File>) {
    for case in cases {
        for client in CLIENTS {
            for transport in TRANSPORTS {
                case.select(transport);
                let counts = allocations::measure(|| match client {
                    Client::Embedded => drop(case.db.request(&case.query.sql)),
                    Client::PgwireSimple => case.wire.round_trip(&case.query),
                });
                record(
                    stream,
                    &json!({
                        "phase": "untimed_allocations", "query": case.query.name, "client": client,
                        "transport": transport, "scope": "Rust allocator requests across benchmark process threads during one serial round trip; includes background activity",
                        "counts": counts,
                    }),
                );
                assert!(
                    counts.observed(),
                    "allocator witness did not observe the request"
                );
            }
        }
    }
    // The stock wire connection runs on other threads. Install the global
    // subscriber only after all timed and allocation requests have finished.
    let trace = trace::Capture::install();
    for case in cases {
        for client in CLIENTS {
            for transport in TRANSPORTS {
                let receipt = case.observe(client, transport, &trace);
                record(stream, &receipt);
                assert_eq!(
                    receipt["complete"], true,
                    "unmatched typed transport witness"
                );
            }
        }
        let lanes = case.plan(Transport::Lanes);
        let documents = case.plan(Transport::Documents);
        record(
            stream,
            &json!({
                "phase": "untimed_plan", "query": case.query.name, "lanes": lanes, "documents": documents,
            }),
        );
        let shape = |plan: &Value| {
            let summary = &plan["summary"];
            [
                "collection",
                "root_operator",
                "access_path",
                "selected_index",
                "storage_mode",
            ]
            .map(|key| summary[key].clone())
        };
        assert!(lanes["summary"].is_object() && documents["summary"].is_object());
        assert_eq!(shape(&lanes), shape(&documents), "different plan shape");
    }
}
