# Maintenance benchmark evidence

The maintenance checkpoint covers retention, rollups, and projection
maintenance through their concrete crate and engine callers. The audit
records the associated workloads and exclusions. The benchmark and
optimization commits share the existing PR.
[Coverage audit](../../benchmark-coverage.md#maintenance-audit) · [PR #1952](https://github.com/cntryl/cassie/pull/1952)

## Build and fixtures

A `fedd3369` restores the original production body of
`retention/window.rs` from `3d764419` and retains the current regression.
B `733d258b` keeps the production change from `46ba6fa4`. Previously
accepted crates, published Midge 0.11.2, identical fixtures, operation
units and release compiler settings stay fixed. Measurements ran with
Rust 1.100.0 on an Apple M5 Pro under macOS 27.3.

Decisions use six alternating pairs on matched executable paths.
The reported paired changes are medians of within-pair percent
changes. P95 describes sample-average operation latency. Process RSS
is a high-water mark. Accounted query memory describes the tracked
request. The CSVs retain the times, rates, result cardinality,
observations and harness quality for every reported case.

## Coverage

The suite adds 19 kernels, 15 subsystem workloads and two embedded
statements. The 38-case inventory includes the two inherited cases.
The schedule kernel measures 65,535 dispatch classifications per
fixture invocation. The window batch performs 8,192 complete
cutoff calculations per sample in 64 invocations of 128 windows.
The latter reaches the changed parser. The suite also checks
timestamp conversion, failed-policy progress, canonical rollup SQL,
group admission, aggregate output, stable row identity and projection
admission, verification and repair decisions.

Both embedded statements use fresh 100,000-row Midge memory fixtures.
The retention case repeatedly enforces a fixed cutoff with no
qualifying deletions. It records one complete scan of 100,000 rows,
two skipped NULL timestamps, no deletions and an unchanged source
generation. The incremental rollup alternates one keyed source-row
update and confirms one recomputed UTC-day group with three source
rows. It verifies the exact sum, count, minimum and maximum through a
rollup rewrite and checks generation, empty maintenance debt and
zero full-scan fallback. The independent runtime counters report
the source update and recomputation even though the generic
retrieval counters for that cursor are zero.

Each output command completes one logical statement and returns
zero result rows. Timed runs disable result, row and lane caches
and invalidate the L1 plan cache in untimed setup. Preliminary
smoke builds on both sides hit the 128 MiB request cap during
full rollup creation. The accepted rollup fixture starts with
a 512 MiB configured request budget for bootstrap. Retention
uses 128 MiB. The timed statements independently enforce a
16 MiB measured peak guard. Existing disk lifecycle fixtures
cover retention, full refresh, projection rebuild, verification and
repair with their own source-row units.

## Original comparison

The default survey measures all 38 cases. The paired comparison
covers six duration cases, the inherited window batch, two composed
policy sizes and both embedded statements. B removes the allocation
used to lowercase a duration unit. All five affected duration
shapes improved across six pairs. Malformed input moved −2.44%
at the median. The two SQL representatives had sub-percent paired
median differences. [Survey](baseline.csv) · [Six pairs](original.csv)

| Workload | Original A | Current B | Paired median | Paired p95 |
| --- | ---: | ---: | ---: | ---: |
| Short duration text | 18.15 ns | 11.56 ns | −37.50% | −37.30% |
| Mixed-case and plural | 18.89 ns | 12.72 ns | −34.01% | −33.86% |
| Unicode whitespace | 21.00 ns | 14.03 ns | −32.45% | −32.96% |
| Unknown unit | 26.81 ns | 19.32 ns | −27.97% | −27.23% |
| Overflow and large integers | 39.06 ns | 32.50 ns | −16.23% | −16.26% |
| Inherited window batch, per plan | 39.13 ns | 31.56 ns | −18.85% | −24.77% |
| 256-policy composition | 23.49 ns | 19.94 ns | −15.01% | −15.37% |
| Explicit retention at 100k rows | 82.72 ms | 82.65 ms | +0.06% | −0.19% |
| Incremental update at 100k rows | 567.34 µs | 568.77 µs | +0.93% | +0.63% |

Fresh paths reproduced a 20.69% paired decrease for cutoff
calculations and a 19.65% decrease for the small policy composition.
The rollup result-type kernel was 1.25 ns slower across six pairs.
Disassembly matched 201 callee instructions and 138 timed-loop
instructions after address normalization. The rollup type function
moved to a different address. Six additional pairs using one
identical B binary moved +0.24% at the median and −0.65% at p95.
The full incremental-update baseline stayed within 1%. Fresh
controls resolved median increases from the projection survey.
The small-group rollup p95 rose 6.93%. Projection p95 increased
6.77% for 128 fields, 5.44% for eight versions and 6.60% for eight
outputs. [Fresh controls](original-controls.csv) · [Same-binary control](result-type-same-binary.csv)

## Candidate selection

Five-second samples on B put 2,613 short-parser and 817 window-batch
top frames in Unicode whitespace splitting. The parser function
itself accounted for 1,470 and 428 top frames. Jev chose a bounded
change to already extracted units at 0.64, compared with 0.20 for
a short ASCII input path and 0.06 for short-number parsing.
The candidate keeps the existing Unicode tokenizer and signed
integer parser. It removes a single terminal ASCII plural byte
and makes one case-insensitive comparison based on the remaining
byte length. Exact lowercase, mixed case, non-ASCII boundaries,
whitespace, numeric overflow and error-priority probes cover the
dispatch. The caller profiles put the repeated row access and
allocation in storage and the engine on the macro path.
[Preregistered targets](../../benchmark-coverage.md#maintenance-optimization-targets)

The unit-dispatch trial `fd7ef52d` passed semantic validation. It
missed the timing targets in six pairs. Short durations moved
+3.00%, the inherited window batch moved +0.85%, and the 256-policy
workload moved +5.44%. Mixed-case parsing improved in four pairs,
inside twice the median absolute deviation. The final parser
retains B's unit matching. [Rejected trial](rejected-unit-dispatch.csv)

The window profile also recorded 236 top frames in `window::micros`.
Its compiled B implementation calls `__divti3` when dividing signed
128-bit nanoseconds by 1,000. The six-pair conversion control put B
at 14.404546 ns. Jev selected converting whole seconds and the
subsecond fraction separately (0.86). The selected change retains
the checked i64 conversion. For a negative instant, rounding the
fraction up before adding it to floor Unix seconds gives the same
microseconds as dividing the original negative nanoseconds toward
zero. Test coverage includes both sides of epoch and second
boundaries, non-UTC offsets and supported minimum and maximum dates.
[Conversion control](conversion-baseline.csv)

## Candidate comparison

C `64134ac9` met all three follow-up latency targets. Its isolated
conversion case performs a UTC microsecond round trip and a second
conversion to milliseconds. The same change reaches the inherited
full cutoff calculation and composed scheduled policy cases.
[Paired candidate results](candidate.csv) · [Default survey](candidate-survey.csv)

| Workload | Current B | Final C | Paired median | Paired p95 | Faster pairs |
| --- | ---: | ---: | ---: | ---: | ---: |
| Timestamp conversion | 15.22 ns | 12.70 ns | −16.30% | −15.58% | 6/6 |
| Cutoff calculation | 30.84 ns | 27.95 ns | −8.68% | −5.97% | 5/6 |
| Inherited window batch, per plan | 30.56 ns | 28.79 ns | −5.71% | −3.32% | 5/6 |
| 8-policy composition | 21.08 ns | 19.86 ns | −5.26% | −8.86% | 5/6 |
| 256-policy composition | 19.66 ns | 19.14 ns | −1.69% | −1.69% | 4/6 |

The conversion, cutoff, inherited plan and small policy changes
exceeded the minimum paired effect and twice the median absolute
deviation. The large policy result is within observed variation.
The harness flagged four of 120 decision summaries and nine of 156
follow-up control summaries as noisy. All are included.
The short and mixed-case duration controls and isolated rollup
result-type control stayed inside their 5% paired guard.

| Embedded SQL, per statement | Current B | Final C | Paired median | Paired p95 |
| --- | ---: | ---: | ---: | ---: |
| Explicit retention, 100k rows | 87.45 ms | 87.61 ms | +1.02% | +1.15% |
| Incremental rollup, 100k rows | 557.15 µs | 558.77 µs | −0.09% | +1.01% |

Both embedded statements stayed within the paired 5% guard.
The initial C retention median exceeded the earlier absolute guard
of 86.78 ms. The same run's B median also exceeded that guard.
The matched comparison held the scan and rollup work constant.

Fresh controls cleared the preliminary survey increases. The
small-group rollup payload moved +1.10% at the median and +0.36%
at p95. Rollup rendering, projection metadata, projection identity
and the short-duration control stayed within the 5% paired guard.
The small policy composition improved 7.11% across fresh pairs
with a 5.19-point median absolute deviation. Treat that follow-up
as diagnostic. The fresh embedded rollup comparison moved −0.15%
at the median and +0.08% at p95, with acceptable harness quality in
all 12 runs. [Candidate controls](candidate-controls.csv)

The six fresh retention pairs measured 80.28 ms on B and 80.86 ms
on C, both below 86.78 ms. Their paired median moved +0.24% and p95
moved +0.46%. All 12 runs had acceptable harness quality. This
repeat preserved the full scan, two skipped rows and exact peak.
[Fresh retention comparison](retention-fresh.csv)

The compiled C conversion removes the signed wide divide from
`window::micros`. Source and independent probes verified the signed
rounding equivalence over 102,270 arithmetic cases and every
regression witness at three offsets. Stored cutoffs and duration
validation retain their exact values and messages.

## Qualification

The ordered local gate passed the focused build, all 346 tests
including the new timestamp rounding regression, strict workspace Clippy,
formatting, test-file policy, benchmark registry and diff checks.
The tests and assertions were authored before their timed wiring
or production changes. The preliminary rollup setup budget failure
was observed on both A and B.

```sh
cargo build --locked -p cassie-maintenance -p cassie-bench-support
cargo test --locked -p cassie-maintenance -p cassie-bench-support
cargo test --locked -p cassie-e2e --test analytics --test domain_models
cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic
cargo fmt --all -- --check
cntryl-tools validate-tests -f crates/cassie-maintenance/src/retention/window.rs
cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- check
cargo bench --locked -p cassie-maintenance -p cassie-e2e --bench tier1_hotpath_maintenance --bench tier2_subsystem_maintenance --bench tier3_system_query --no-run --message-format=json-render-diagnostics
```

The 474 Cargo compiler target profiles and all 38 smoke contracts
match across A, B and the candidate. Every result, result cardinality,
path and operation counter was checked. The retention statement
peaked at 3,227 accounted bytes. The rollup update peaked at 9,008
bytes for amount 2 and 9,013 bytes for amount 13 on all three builds.
Stress records the last timed invocation's peak per sample. The
validation checks the exact peak against the last update value by
counting completed statements. The raw measured peaks are kept in
the CSVs. Both timed statements use zero result-cache hits and
zero workload fallbacks.
