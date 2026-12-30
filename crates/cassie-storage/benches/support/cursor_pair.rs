use std::path::PathBuf;
use std::time::Instant;

use cassie_core::request::{Interruption, RequestCancellation, RequestMemory};
use cassie_core::types::Value;
use cassie_storage::adapter::{Midge, MidgeRowCursor, RowDecode, StorageRequestContext};
use serde::Serialize;
use serde_json::json;

use super::heap_lanes::{row_id, row_value, wide8_fixture, ROWS};

#[path = "cursor_pair/allocations.rs"]
mod allocations;

const DEMAND: usize = 256;
const REQUEST_BUDGET: usize = 64 * 1024 * 1024;
const PAIRS: usize = 6;
const FIELDS: [&str; 2] = ["b1", "n1"];
const OUTPUT: &str = "tier2-storage-heap-cursor-pairs.json";

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Path {
    DirectLanes,
    TypedDocuments,
}

impl Path {
    fn pair(index: usize) -> [Self; 2] {
        if index.is_multiple_of(2) {
            [Self::DirectLanes, Self::TypedDocuments]
        } else {
            [Self::TypedDocuments, Self::DirectLanes]
        }
    }
}

pub(super) fn run_if_selected() {
    if !manual_tier2_full() {
        return;
    }
    let midge = wide8_fixture();
    midge.configure_lane_cache_budget(0);
    let initial_lane_cache = midge.lane_cache_metrics();

    let checked_before = Path::pair(0).map(|path| {
        let (scan, reads) = with_reads(&midge, || scan(&midge, path, true));
        Evidence { path, scan, reads }
    });
    let pairs: [[TimedArm; 2]; PAIRS] = std::array::from_fn(|index| {
        Path::pair(index).map(|path| {
            let ((scan, duration_ns), reads) = with_reads(&midge, || {
                let start = Instant::now();
                let scan = scan(&midge, path, false);
                (scan, start.elapsed().as_nanos())
            });
            TimedArm {
                evidence: Evidence { path, scan, reads },
                duration_ns,
            }
        })
    });
    let allocation_pass = Path::pair(1).map(|path| {
        let ((scan, counts), reads) = with_reads(&midge, || {
            allocations::measure(|| scan(&midge, path, false))
        });
        assert!(counts.observed(), "no allocator requests observed");
        AllocationArm {
            evidence: Evidence { path, scan, reads },
            counts,
        }
    });
    let checked_after = Path::pair(1).map(|path| {
        let (scan, reads) = with_reads(&midge, || scan(&midge, path, true));
        Evidence { path, scan, reads }
    });
    let final_lane_cache = midge.lane_cache_metrics();
    assert_eq!(initial_lane_cache.max_bytes, 0);
    assert_eq!(final_lane_cache, initial_lane_cache);
    write_receipt(&json!({
        "issue": 1870,
        "dispatch": {"workflow": "Bench Tiers 1–3", "tier": "tier2", "profile": "full"},
        "commit": std::env::var("GITHUB_SHA").expect("GitHub source commit"),
        "run_id": std::env::var("CASSIE_BENCH_RUN_ID").expect("GitHub run identity"),
        "runner_os": std::env::consts::OS,
        "runner_arch": std::env::consts::ARCH,
        "toolchain_pin": include_str!("../../../../rust-toolchain.toml"),
        "table": "wide8",
        "fields": FIELDS,
        "fixture": "one immutable 2048-row Midge memory table, committed before all readers",
        "rows_per_scan": ROWS,
        "rows_requested_per_page": DEMAND,
        "request_budget_bytes": REQUEST_BUDGET,
        "timed_pairs": pairs,
        "initial_exact_reads": checked_before,
        "final_exact_reads": checked_after,
        "untimed_allocation_pass": allocation_pass,
        "allocation_scope": "successful Rust allocation and reallocation requests on the synchronous cursor caller thread",
        "allocation_boundary": "fresh cursor and request setup through cursor drop; excludes value oracle and receipt construction",
        "timing_boundary": "same cursor window with allocation counting disarmed",
        "reallocation_bytes": "requested new size per successful resize, including in-place resizes",
        "field_entry_scope": "actual document object entries or typed lane slots in exact read passes; no SQL value conversion or typed operator runs",
        "lane_cache": {"before": initial_lane_cache, "after": final_lane_cache},
    }));
}

fn manual_tier2_full() -> bool {
    if std::env::var("GITHUB_WORKFLOW").as_deref() != Ok("Bench Tiers 1–3")
        || std::env::var("GITHUB_EVENT_NAME").as_deref() != Ok("workflow_dispatch")
        || std::env::var("BENCH_PROFILE").as_deref() != Ok("full")
        || std::env::var("BENCH_OWNER").as_deref() != Ok("tier2_subsystem_storage")
    {
        return false;
    }
    let event_path = std::env::var_os("GITHUB_EVENT_PATH").expect("GitHub dispatch event path");
    let event = std::fs::read(event_path).expect("GitHub dispatch event");
    let event: serde_json::Value = serde_json::from_slice(&event).expect("decode dispatch event");
    event["inputs"]["tier"].as_str() == Some("tier2")
}

#[derive(Serialize)]
struct Evidence {
    path: Path,
    scan: Scan,
    reads: StorageReads,
}

#[derive(Serialize)]
struct TimedArm {
    #[serde(flatten)]
    evidence: Evidence,
    duration_ns: u128,
}

#[derive(Serialize)]
struct AllocationArm {
    #[serde(flatten)]
    evidence: Evidence,
    counts: allocations::Counts,
}

#[derive(Serialize)]
struct StorageReads {
    scans_opened: u64,
    entries_examined: u64,
}

impl StorageReads {
    fn snapshot(midge: &Midge) -> Self {
        Self {
            scans_opened: midge.query_scans_opened_for_diagnostics(),
            entries_examined: midge.query_scan_entries_for_diagnostics(),
        }
    }
}

fn with_reads<T>(midge: &Midge, run: impl FnOnce() -> T) -> (T, StorageReads) {
    let before = StorageReads::snapshot(midge);
    let result = run();
    let after = StorageReads::snapshot(midge);
    (
        result,
        StorageReads {
            scans_opened: after.scans_opened - before.scans_opened,
            entries_examined: after.entries_examined - before.entries_examined,
        },
    )
}

#[derive(Serialize)]
struct Scan {
    rows: usize,
    nonempty_pages: usize,
    checked_field_entries: Option<usize>,
    peak_accounted_request_bytes: usize,
    accounted_request_bytes_after_drop: usize,
}

#[derive(Default)]
struct Returned {
    rows: usize,
    pages: usize,
    checked_entries: usize,
}

impl Returned {
    fn append(&mut self, rows: usize) {
        assert!(rows <= DEMAND, "cursor exceeded requested page demand");
        self.rows += rows;
        self.pages += 1;
    }
}

fn scan(midge: &Midge, path: Path, exact: bool) -> Scan {
    let cancellation = RequestCancellation::new();
    let memory = RequestMemory::new(REQUEST_BUDGET);
    let controls =
        StorageRequestContext::new(None, Interruption::new(None, &cancellation), &memory);
    let mut cursor = midge
        .open_row_cursor(
            "wide8",
            RowDecode::ProjectedHistorical(FIELDS.into_iter().map(str::to_owned).collect()),
        )
        .expect("open matched row cursor")
        .expect("heap row cursor");
    let returned = match path {
        Path::DirectLanes => read_lanes(midge, &mut cursor, &controls, exact),
        Path::TypedDocuments => read_documents(midge, &mut cursor, &controls, exact),
    };
    drop(cursor);
    assert_eq!(returned.rows, ROWS);
    assert_eq!(memory.current_bytes(), 0);
    if exact {
        assert_eq!(returned.checked_entries, ROWS * FIELDS.len());
    }
    Scan {
        rows: returned.rows,
        nonempty_pages: returned.pages,
        checked_field_entries: exact.then_some(returned.checked_entries),
        peak_accounted_request_bytes: memory.peak_bytes(),
        accounted_request_bytes_after_drop: memory.current_bytes(),
    }
}

fn read_lanes(
    midge: &Midge,
    cursor: &mut MidgeRowCursor,
    controls: &StorageRequestContext<'_>,
    exact: bool,
) -> Returned {
    let mut returned = Returned::default();
    loop {
        let page = cursor
            .try_next_lanes(midge, DEMAND, controls)
            .expect("direct lane read")
            .expect("fixture stays eligible for direct lanes");
        if page.rows() == 0 {
            break;
        }
        if exact {
            assert_eq!(page.fields(), FIELDS);
            assert_eq!(page.lanes().len(), FIELDS.len());
            for lane in page.lanes() {
                assert_eq!(lane.len(), page.rows());
            }
            for index in 0..page.rows() {
                let (value, nullable) = expected(returned.rows + index);
                assert_eq!(page.lanes()[0].value_at(index), Value::Int64(value));
                assert_eq!(
                    page.lanes()[1].value_at(index),
                    nullable.map_or(Value::Null, Value::Int64)
                );
            }
            returned.checked_entries += page.lanes().len() * page.rows();
        }
        std::hint::black_box(page.lanes());
        returned.append(page.rows());
    }
    returned
}

fn read_documents(
    midge: &Midge,
    cursor: &mut MidgeRowCursor,
    controls: &StorageRequestContext<'_>,
    exact: bool,
) -> Returned {
    let mut returned = Returned::default();
    loop {
        let page = cursor
            .try_next_typed_documents(midge, DEMAND, controls)
            .expect("typed document read")
            .expect("fixture stays eligible for typed documents");
        if page.is_empty() {
            break;
        }
        if exact {
            for (index, document) in page.iter().enumerate() {
                let row = returned.rows + index;
                let (value, nullable) = expected(row);
                let fields = document
                    .document()
                    .payload
                    .as_object()
                    .expect("projected object");
                assert_eq!(document.id(), row_id(row));
                assert_eq!(fields.get("b1"), Some(&json!(value)));
                assert_eq!(fields.get("n1"), Some(&json!(nullable)));
                returned.checked_entries += fields.len();
            }
        }
        std::hint::black_box(&page);
        returned.append(page.len());
    }
    returned
}

fn expected(row: usize) -> (i64, Option<i64>) {
    let value = row_value(row);
    (value, (!row.is_multiple_of(10)).then_some(value))
}

fn write_receipt(receipt: &serde_json::Value) {
    let directory = std::env::var_os("STRESS_OUTPUT_DIR")
        .map_or_else(|| PathBuf::from("target/stress"), PathBuf::from);
    std::fs::create_dir_all(&directory).expect("create heap cursor receipt directory");
    let bytes = serde_json::to_vec_pretty(receipt).expect("encode heap cursor receipt");
    std::fs::write(directory.join(OUTPUT), bytes).expect("write heap cursor receipt");
}
