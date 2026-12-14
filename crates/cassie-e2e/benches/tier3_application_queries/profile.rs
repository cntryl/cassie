//! Where one query's time goes: a CPU profile of its repeated execution.
//!
//! The profiler samples every thread of the benchmark process at a fixed
//! CPU-time interval, so a pgwire capture covers the client, the server's
//! protocol handling and the engine together. `classify` charges each
//! sampled stack to a lifecycle phase, a kind of work and a function.
//!
//! Timing samples never run under the profiler; this capture is a separate
//! loop after them.

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::classify::{clean, qualify, summarize};

/// One profiled loop: its sampled stacks, innermost frame first.
pub(super) struct Capture {
    pub(super) requests: u64,
    pub(super) wall_ns: u128,
    pub(super) cpu_ns: u128,
    pub(super) period_ns: u128,
    pub(super) stacks: Vec<(Vec<String>, u64)>,
    report: pprof::Report,
}

/// Runs `request` repeatedly under the profiler for at least `minimum` and at
/// least `min_requests` times.
pub(super) fn capture(
    hz: i32,
    minimum: Duration,
    min_requests: u64,
    mut request: impl FnMut(),
) -> Capture {
    let guard = pprof::ProfilerGuardBuilder::default()
        .frequency(hz)
        .blocklist(&["libgcc", "vdso"])
        .build()
        .expect("start CPU profiler");
    let cpu_before = process_cpu_ns();
    let started = Instant::now();
    let mut requests = 0_u64;
    while requests < min_requests || started.elapsed() < minimum {
        request();
        requests += 1;
    }
    let wall_ns = started.elapsed().as_nanos();
    let cpu_ns = process_cpu_ns() - cpu_before;
    let report = guard.report().build().expect("build CPU profile");
    let stacks = report
        .data
        .iter()
        .map(|(frames, count)| {
            let names = frames
                .frames
                .iter()
                .flat_map(|frame| {
                    frame
                        .iter()
                        .map(|symbol| qualify(&clean(&symbol.name()), symbol.filename.as_deref()))
                })
                .collect();
            (names, u64::try_from(*count).unwrap_or(0))
        })
        .collect();
    Capture {
        requests,
        wall_ns,
        cpu_ns,
        period_ns: 1_000_000_000 / u128::from(hz.unsigned_abs()),
        stacks,
        report,
    }
}

fn process_cpu_ns() -> u128 {
    let time = rustix::time::clock_gettime(rustix::time::ClockId::ProcessCPUTime);
    u128::try_from(time.tv_sec).expect("non-negative CPU seconds") * 1_000_000_000
        + u128::try_from(time.tv_nsec).expect("non-negative CPU nanoseconds")
}

impl Capture {
    /// The JSON event for this capture. Shares are of all samples; the
    /// per-request figures spread the measured process CPU time by share.
    pub(super) fn event(&self, top: usize) -> Value {
        let summary = summarize(&self.stacks, top);
        let total = summary.total.max(1);
        let cpu_per_request = self.cpu_ns / u128::from(self.requests);
        let share = |count: u64| {
            let count = u128::from(count);
            json!({
                "share": f64_ratio(count, u128::from(total)),
                "cpu_ns_per_request": cpu_per_request * count / u128::from(total),
            })
        };
        let named = |rows: &[(String, u64)]| {
            rows.iter()
                .map(|(name, count)| {
                    let mut row = share(*count);
                    row["name"] = Value::from(name.as_str());
                    row
                })
                .collect::<Vec<_>>()
        };
        json!({
            "requests": self.requests,
            "wall_ns_per_request": self.wall_ns / u128::from(self.requests),
            "cpu_ns_per_request": cpu_per_request,
            // Above 1, threads worked in parallel; below 1, the request waited.
            "cpu_per_wall": f64_ratio(self.cpu_ns, self.wall_ns),
            "samples": summary.total,
            // Sampled CPU time over measured CPU time; well below 1 means
            // the profiler lost samples and the shares are less certain.
            "sample_coverage": f64_ratio(u128::from(summary.total) * self.period_ns, self.cpu_ns),
            // Each phase's share, and inside it the share of each kind of work.
            "phases": summary.phases.iter()
                .map(|(phase, components)| {
                    let mut row = share(components.values().sum());
                    row["components"] = components.iter()
                        .map(|(component, count)| ((*component).to_owned(), share(*count)))
                        .collect::<serde_json::Map<_, _>>()
                        .into();
                    ((*phase).to_owned(), row)
                })
                .collect::<serde_json::Map<_, _>>(),
            "allocation": share(summary.allocation),
            "memory_copy": share(summary.copy),
            "cassie_functions": named(&summary.functions),
            "leaf_symbols": named(&summary.leaves),
        })
    }

    /// Writes folded stacks and an SVG flame graph next to each other.
    pub(super) fn write(&self, directory: &Path, stem: &str) {
        std::fs::create_dir_all(directory).expect("create profile directory");
        let mut folded = self
            .stacks
            .iter()
            .map(|(stack, count)| {
                let frames = stack.iter().rev().map(String::as_str).collect::<Vec<_>>();
                format!("{} {count}", frames.join(";"))
            })
            .collect::<Vec<_>>();
        folded.sort();
        std::fs::write(
            directory.join(format!("{stem}.folded")),
            folded.join("\n") + "\n",
        )
        .expect("write folded stacks");
        let svg = std::fs::File::create(directory.join(format!("{stem}.svg")))
            .expect("create flame graph");
        self.report.flamegraph(svg).expect("write flame graph");
    }
}

/// `numerator / denominator` rounded to three decimals.
fn f64_ratio(numerator: u128, denominator: u128) -> f64 {
    if denominator == 0 {
        return 0.0;
    }
    let permille = (numerator * 1000 + denominator / 2) / denominator;
    f64::from(u32::try_from(permille).unwrap_or(u32::MAX)) / 1000.0
}
