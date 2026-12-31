# Time-series mixed workload qualification (#1350)

This page records the harness, its deterministic correctness verdict, the run
command and the evidence. It records no throughput or latency result. The
machine used for development is never quiet, so every rate or latency number a
smoke run prints is not-quiet evidence and decides nothing.

## Harness

`benches/tier5_time_series_mixed.rs` drives `benches/support/workloads/time_series_mixed*`
on a native-disk store with a fixed one-day time-series index partitioned by
device: one writer with 128-event checkpointed batches, four prepared range
readers, and one maintenance worker. A mixed run executes a full rollup refresh,
a 2% out-of-order correction burst, and explicit scheduled retention.

## Correctness verdict (deterministic)

The verdict is a set of exact counts and exact model comparisons. Nothing in it
depends on how fast the machine ran.

| Criterion | How it is decided |
|---|---|
| Reader pages | A synchronized probe opens a repeatable-read snapshot, reads the projection checkpoint inside it, and checks that it includes the last acknowledgement observed before BEGIN. It runs sampled prepared pages and compares them with the independent event model replayed through that checkpoint. |
| Backfill | When the whole correction burst is acknowledged (counter equality with the 2% expected count), a keyset-paginated probe compares every row against the model at its snapshot's checkpoint. |
| Retention | Retention starts only after the refresh, the correction drain and their probes are complete, so the model's retention state is known. After it, the policy-reported deleted rows must equal the model's expired-row count, no expired row may remain, and a page probe and the final reopened relation comparison run against the retained model. |
| Ingest accounting | Every offered event is acknowledged. After the workers join and the timed window ends, reopen the store and compare the durable checkpoint, keyset-paginated relation, deterministic range pages and grouped totals against the model. If refresh completed and there is no debt, require the reopened rollup to serve the grouped query. |
| Phase release | The contract minutes are release times. A phase never starts early, and a phase the measured window did not reach runs to completion afterwards. There is no completion deadline; the hang guards abort a wedged run and never decide a verdict. |

## Timing criteria that stay open

These are recorded with raw samples and printed as open, and they are not part of
the verdict:

- steady-ingest backlog stable through the window (the correction burst is
  accounted separately and excluded from this backlog);
- an ingest-only run finds a sustainable rate, and mixed ingest at 50% of it;
- mixed range-read p95 within 2x reader-only p95.

They stay open because they are throughput and latency claims. The owner rule is
that there is no quiet-machine measurement campaign on the development machine,
so a decision needs a quiet qualification host.

## Smoke findings and their causes

| Finding | Cause | Resolution |
|---|---|---|
| Oracle page mismatch | Harness. A probe requested when the refresh finished ran while retention was already deleting rows, but the model assumed retention had not run. | Retention is released only after the refresh, correction drain and earlier probes finish. |
| Retention reported complete with old rows present | Harness. The progress lookup used the unqualified policy name, found no row, and read that as "no pending cutoff". The lookup now matches the qualified name and a missing row aborts. | Fixed in the harness; progress is checked by scanned-row counters. |
| Retention not completing in 180 s | Harness. The retention loop had a 180 s deadline. Retention scans 256 rows per batch in id order, so a 100k-row table needs about 400 batches. | The deadline is gone. Each batch must advance the scanned-row counter or the run aborts, and the deleted-row count is checked exactly. |
| Backlog above the stability bound | Harness accounting. The 2,000-event correction burst and the writer quiesced for the refresh counted as steady backlog. | The burst is accounted separately; stability is an open timing criterion. |

No engine defect was found in the retention, refresh or snapshot paths by this
pass. These engine observations are not defects: a full rollup refresh does not publish while the source commits
(by design, the harness quiesces the writer), the earlier unpaginated relation read cost about
5.5 KB of query memory per row, time-series pages are not limited early, and
`event_at::TEXT` skips the time-series path without a fallback counter. One
retention batch of 256 scanned rows took on the order of a second at 100k rows on
the loaded machine; that is a latency observation and is open.

## Run command

Run **Bench Product** from `main` with `metric=time-series` and `profile=full`
for the hosted Linux ARM64 qualification. This runs the qualification matrix
directly. A `metric=non-vector`, `profile=full` dispatch includes the same
matrix after the existing single-cell product benchmark. That single-cell
benchmark starts from a pinned rate of 2,000 events per second and offers
1,000 events per second in its mixed phase.

The qualification runs three measured phases at 100k events and 16 devices
before proceeding to 100k/1,024, 250k/16, and 250k/1,024. Each mixed phase uses
half of that cell's measured sustainable ingest-only rate and the registered
ten-minute window. Both campaigns use the registered 8 GiB per-query memory
budget.

The `qualification-1350` subdirectory of the time-series product artifact
contains the separate raw phases, stress report and `qualification.json`.
The receipt lists the phases with raw evidence and records the reason if the
campaign stops before the next phase or cell. A timing miss stops progression
through the matrix. A correctness failure also fails the benchmark after its
available evidence is saved. A scheduled retention statement that reaches
its request deadline fails the benchmark and saves a separate receipt with
the attempted batch, completed batches, last observed catalog progress, and
completed phase evidence. The receipt retains per-second samples with the
measured range and the first shutdown sample index. Samples between the
end of that range and the shutdown index cover finishing work. The final
oracle is absent because retention may have made only partial progress.
The `all` and `smoke` choices continue through the existing product path.

### Historical workstation commands

The following command selected the full matrix with the Apple M5 host profile:

```sh
CASSIE_BENCH_DEPLOYMENT_PROFILE_ID=workstation-apple-m5-arm64-apfs \
  cargo bench --locked --bench tier5_time_series_mixed
```

Run the native pilot on a quiet Apple M5 host with smoke overrides unset. The
`100k:16` selection runs the ingest-only, reader-only, and mixed scenarios for
100,000 seed events and 16 devices. The mixed scenario uses the measured
ingest and reader baselines.

```sh
env -u CASSIE_BENCH_PRODUCT_PROFILE \
  CASSIE_BENCH_DEPLOYMENT_PROFILE_ID=workstation-apple-m5-arm64-apfs \
  CASSIE_BENCH_TS_MIXED_ONLY=100k:16 \
  cargo bench --locked --bench tier5_time_series_mixed
```

Harness smoke run, the deterministic correctness verdict at a small fixed seed:

```sh
CASSIE_BENCH_DEPLOYMENT_PROFILE_ID=workstation-apple-m5-arm64-apfs \
CASSIE_BENCH_TS_MIXED_SMOKE_EVENTS=20000 \
CASSIE_BENCH_TS_MIXED_ONLY=smoke:16 \
CASSIE_BENCH_TS_MIXED_TIME_SCALE_PERCENT=5 \
CASSIE_BENCH_TS_MIXED_SMOKE_MIXED_ONLY_RATE=512 \
  cargo bench --locked --bench tier5_time_series_mixed
```

`CASSIE_BENCH_TS_MIXED_SMOKE_MIXED_ONLY_RATE` pins the ingest-only point so only
the mixed scenario runs. The run prints `correctness verdict: PASS` and each open
timing criterion. The stress runner reports its own sample-count quality row as
invalid for one sample; that row is a measurement-quality note, not a correctness
result.

## Evidence

Each scenario writes raw JSON under `target/time-series-mixed-1350/` by
default. The native pilot uses these raw reports. Explicit product invocations
set `CASSIE_BENCH_PRODUCT_PROFILE` and also write
`time_series_dashboard.json` and `time_series_ingest.json` for the mixed
scenario in the same evidence directory.
The report keeps scenario-wide offered and acknowledged totals for drain
accounting. The measured window has separate event deltas and reader and
writer latency samples captured at its start and end. Bracket attempts and
post-window drain are excluded from those measurements. The sampler retains
scenario-wide samples, including backlog and peak RSS. The half-open
`window_sample_range` selects the ticks inside the measured interval. Steady
growth uses the two boundary counts, excluding the correction burst. A later
drain cannot erase growth inside the window. The mixed report includes the
reader-only p95 and the ratio whenever that baseline was measured. A pinned
smoke or product run leaves both values absent.

Clean smoke run (20,000 seed events, 16 devices, 5% time scale, loaded machine, so
all rates are not-quiet and decide nothing): `correctness verdict: PASS`. The run
acknowledged 40,592 of 40,592 offered events, drained all 400 of 400 expected
correction events, ran 4 snapshot probes (3 page probes and 1 full-relation
probe) with 0 mismatches, and retention ran 205 batches, reported 10,232 deleted
rows against 10,232 expected, with 0 expired rows remaining. The one open timing
criterion printed was the steady-ingest backlog stability. The 100k-seed smoke
configuration was not rerun on the final harness; the pre-fix 100k run is the
failing baseline recorded above.
