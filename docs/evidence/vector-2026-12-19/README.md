# Vector benchmark evidence

The [coverage matrix](../../benchmark-coverage.md#vector-audit) maps distance
operations, coordinate conversions, exact ranking, and ANN algorithms to
their callers. The benchmark changes retain the three existing isolated
metrics and the three existing subsystem cases. The embedded cases reuse
the registered local-storage vector fixture.

## Sources and environment

- A `316411ca` restores the production portion of `brute_force.rs` from `3d764419`.
  The benchmark source and both newer invariant tests are the same.
- B `3de7daa1` keeps the guarded partition optimization published by `46ba6fa4`.
- C `f7c378ba` adds guarded coordinate narrowing. All three include the
  accepted core, runtime, and SQL work and the same fixture source. All 474
  compiler profiles and feature selections matched across the builds.

The local comparison uses Apple M5 Pro, macOS arm64, Rust 1.100.0 and
optimized builds. Each decision comparison uses six pairs, alternating
the order and running both sides at the same executable path. Each
default run has one warmup and five measured samples. The p95 is computed
from five sample-average latencies per completed operation. Percentage
changes take the median of the within-pair changes. Duration batches count
completed queries. Tier 2 counts candidates examined, probes emitted or
complete compositions according to the workload. Tracked query memory
and process RSS are separate observations. The peak column is the largest
tracked charge in a comparison, and the RSS column is the median of
process high-water marks, which can include earlier cases in that run.

The 100,000-row embedded fixture runs on local Midge with result caching
disabled. It obtains 20 results per query. The exact and ANN search paths
use the same fixed 3D L2 query. The ANN cases verify access path, fallback,
and tie-aware recall against the exact query, with a 0.90 floor and separate
strict ID overlap. Setup, index preparation, and recall checks are outside
the timed query.

## Survey and standalone ranking comparison

The [default survey](baseline.csv) covers 38 isolated kernels,
33 subsystem cases and three embedded queries on each build. This adds
35 Tier 1 and 30 Tier 2 cases. The checkpoint's 74 results were all
acceptable. The original-side survey had two noisy cases, L2 mismatch and
the eight-list IVFFlat probe.

The public helper scores owned candidates and consumes the input vectors.
The expanded fixtures retain that ownership boundary. The preflight
compares exact IDs and represented score bits against an independent full
sort. The previously published prefix partition is exercised on shuffled
scores, tied scores, ordered runs, and varied retained counts. The SQL
executor uses a separate streaming top-k implementation.

The [original comparison](ranking.csv) records 12 cases over six pairs.
All run summaries in that comparison were acceptable.

| Input, per candidate | A median | B median | Median change | p95 change |
| --- | ---: | ---: | ---: | ---: |
| Shuffled, 1,024 | 33.58 ns | 25.83 ns | −26.14% | −25.38% |
| Tied, 1,024 | 43.53 ns | 25.97 ns | −39.54% | −40.61% |
| Shuffled, 2,048 | 34.57 ns | 24.87 ns | −27.95% | −28.13% |
| Ascending, 1,024 | 24.47 ns | 23.57 ns | −0.63% | +0.22% |
| Descending, 1,024 | 23.74 ns | 23.52 ns | −2.29% | −4.89% |
| Ordered prefix, shuffled suffix, 1,024 | 34.19 ns | 33.95 ns | −1.97% | −4.31% |

Shuffled and tied fixtures in the table improved in all six pairs.
The ascending, descending, and ordered-prefix controls stayed within
5% of the original at both the median and p95. The original 1k mixed
fixture measured a 6.54% lower median with four faster pairs and 6.56
percentage points of median absolute deviation. It did not meet the
claim threshold. Retain guarded partition for the confirmed cases.

Before the performance survey, the first strict Clippy run caught four
benchmark-source issues. The corrected bundle passed the repeated gate.
The first default survey additionally rejected 17 tiny measurements at
the kernel quality gate. The revised cases use eight opaque prebuilt
inputs and accumulate each observed result, with independent preflight
on each input. The T2 and T3 executables were byte-identical before and
after this Tier 1 repair on both variants. Accepted measurements use
the repaired source.

## Coordinate conversion candidate

Five-second stack samples on B found decimal formatting and parsing in
both the normalization round trip and the loader-backed HNSW search.
The survey measured 24.58 µs per 384-coordinate normalization, 96.23 µs
per 1,536-coordinate normalization and 20.71 µs per vector for the
384-coordinate round trip. These guided the [optimization targets](../../benchmark-coverage.md#vector-optimization-targets).

C `f7c378ba` retains the ranking change and narrows representable normal
coordinates through the existing core REAL conversion. The range check
still rejects nonfinite and out-of-range inputs. Signed zero is preserved.
Nonzero subnormal-range inputs and exact f32 halfway cases use the existing
decimal conversion. Normalization computes its original magnitude and uses
the guarded conversion for each quotient. Denormalization keeps its
existing normalized-value checks and MAX clamp.

This distinction preserves represented coordinates. For example,
the f64 midpoint `1 + 2^-24` formats as `1.0000000596046448`, which
the legacy decimal parse rounds to `0x3f800001`. Native narrowing rounds
that exact binary midpoint to `0x3f800000`. Every finite f32 midpoint is
representable in f64. A decimal that rounds back to its source f64 can
only disagree with the native result when the source is itself at a
rounding threshold. The guard checks the discarded significand bits for
that threshold at normal magnitude and retains decimal narrowing in
the subnormal range.

Jev selected the guarded conversion with probability 0.68. Its 0.33
rounding-gap lead was investigated with a source argument and an
independent native-float model. Across 41,404 signed inputs, the guarded
model matched the legacy decimal path. The model found different
unguarded results at 1,910 midpoints and eight below-minimum cases.
The Rust regressions independently compare exact historical bits at the
midpoints and neighbors, range boundaries and mixed normalized vectors.

### Local kernel and subsystem measurements

The [conversion comparison](conversion.csv) covers 13 isolated kernels,
all 33 subsystem cases and three embedded queries. All gains in the table
held across six of six pairs and exceeded 5% and twice the median absolute
deviation. The normalization, round trip and controlled HNSW targets
were exceeded.

| Workload | B median | C median | Median change | p95 change |
| --- | ---: | ---: | ---: | ---: |
| Normalize 384 coordinates | 24.59 µs | 1.41 µs | −94.35% | −94.37% |
| Normalize 1,536 coordinates | 96.02 µs | 5.62 µs | −94.17% | −94.17% |
| Narrow one finite coordinate | 27.03 ns | 2.22 ns | −91.80% | −91.85% |
| Reconstruct one finite coordinate | 25.78 ns | 3.40 ns | −86.84% | −86.69% |
| Normalize and reconstruct, per 384D vector | 19.49 µs | 2.48 µs | −87.29% | −87.21% |
| In-memory HNSW search, 128 records | 12.06 µs | 8.19 µs | −32.23% | −32.40% |
| Controlled HNSW, 512 records | 22.95 µs | 16.23 µs | −30.04% | −28.64% |

The halfway fixture retained decimal narrowing and changed +1.75% at the
median, from 59.82 ns to 60.56 ns. Out-of-range rejection changed −0.31%
and the reconstruction clamp changed +2.99%. HNSW insert and replacement
improved 11.13% and 13.13% in their maintenance fixtures. Graph-build
medians changed by less than 3%. The usual 384D distance controls exercise
existing SIMD dispatch on this arm64 build.

## Embedded query measurements

All six pairs were acceptable for each query.

| 100,000-row workload | B median | C median | Median change | p95 change | Throughput change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Exact | 26.004 ms | 26.064 ms | +0.39% | +0.06% | −0.38% |
| Persisted HNSW | 685.85 µs | 654.40 µs | −4.63% | −4.30% | +4.86% |
| Persisted IVFFlat | 175.22 ms | 169.97 ms | −2.99% | −2.91% | +3.09% |

Persisted HNSW was faster in all six pairs and fell short of its 5% target.
The IVFFlat difference was below the same decision threshold. Exact
search stayed within 1% at both median and p95. These measurements use
the local embedded engine and Midge fixture.

Each query returned 20 rows on its expected access path. Result cache
hits and fallbacks were zero. HNSW returned score-equivalent neighbors
at the tied cutoff, yielding 1.00 tie-aware recall and 0.00 strict ID
overlap against the exact result. IVFFlat had 1.00 for both measures.
The fixed fixture establishes equivalence for these queries. Wider vectors
and selective filters are tracked in the [recall qualification issue](https://github.com/cntryl/cassie/issues/1365).

| Access path | Candidates per query | Recorded reads per query | Tracked peak |
| --- | ---: | ---: | ---: |
| Exact | 100,000 | 0 default, 1 smoke | 32,985 B |
| Persisted HNSW | 33 | 186 | 646,289 B |
| Persisted IVFFlat | 23,979 | 71,939 | 18,739,519 B |

The exact read counter divides aggregate reads by completed queries with
integer rounding. The default value of zero can include underlying reads.

## Direct comparison with the original vector code

The [final comparison](final.csv) measures the combined ranking and
conversion changes against A across 21 cases. All gains in the table met
the decision threshold and were faster in all six pairs.

| Workload | Original A | Final C | Median change | p95 change | Throughput change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Normalize 384 coordinates | 24.47 µs | 1.40 µs | −94.28% | −94.26% | +1,647.24% |
| Normalize 1,536 coordinates | 95.47 µs | 5.59 µs | −94.15% | −94.11% | +1,608.05% |
| Normalize and reconstruct, per 384D vector | 19.63 µs | 2.45 µs | −87.53% | −87.31% | +701.70% |
| Controlled HNSW, 512 records | 23.28 µs | 17.33 µs | −26.36% | −23.81% | +35.80% |
| Shuffled ranking, per candidate at 1,024 | 33.00 ns | 23.72 ns | −28.70% | −26.48% | +40.26% |
| Tied ranking, per candidate at 1,024 | 43.78 ns | 24.65 ns | −42.12% | −42.92% | +72.79% |

The legacy mixed 1k ranking improved 9.44% with five faster pairs and a
4.88 percentage point median absolute deviation. It remained below twice
that deviation. The [fresh A/C controls](final-controls.csv) repeated
the three cases with a noisy summary. All were acceptable on repeat.
The ordered-prefix fixture changed −6.35% at median and −4.83% at p95,
the 2,048-candidate shuffled fixture changed −23.80% and −27.11%, and the
controlled HNSW budget refusal changed −22.55% and −21.94%.

## Repeat measurements and limits

The [targeted B/C controls](conversion-controls.csv) repeated the
64-candidate shuffle and four cases with a noisy summary. The
[full subsystem repeat](conversion-full-repeat.csv) restored the original
33-case run order to check variable results on another matched path.

The 64-candidate shuffle changed +4.49% at median and +6.61% at p95 in the
initial B/C comparison. The targeted repeat measured +1.91% and +1.14%
with noisy summaries on both sides. The full subsystem repeat measured
21.14 ns and 22.16 ns per candidate, a +5.04% paired median and +5.85% p95
with 2.93 percentage points of median absolute deviation. The ranking
implementation is identical between B and C. Disassembly found shifts in
addresses and the same 590-instruction count. The timing cause is unresolved.
The final build measured 19.07% faster than A on that fixture in six
acceptable pairs.

The IVFFlat request with missing bounds cost about 2–3 ns. The targeted
repeat showed +14.04% median and +13.62% p95, about 0.32 ns median spread
between builds, with three noisy summaries on each side. The full
subsystem repeat measured 0.00% at median and p95, also with three noisy
summaries per side. The early return occurs before coordinate conversion
and its 21 executed instructions match after normalizing linked addresses.
This fixture establishes refusal behavior. Its small timing difference
remains inconclusive.

The targeted HNSW budget-refusal and removal repeats were acceptable in
all pairs and reduced median latency by 16.48% and 10.27%. The canceled
request had one noisy summary on repeat and retained the same result and
request-memory behavior. The full subsystem repeat also had noisy
summaries for the zero-k ranking and compact IVFFlat validation controls.
The primary comparisons use the original fixture and run order.

The retained code addresses the measured conversion path. IVFFlat prefix
selection and HNSW build-input ownership remain untested optimization
candidates. The embedded evidence covers a local 3D L2 fixture, and the
decision on standalone ranking uses its own in-memory measurements.

## Source review and validation

The three regressions were authored at `d2fbcbf3` before the conversion
change. Their assertions establish equivalence, so there is no observed
failing production baseline for them. The review traced the finite
normalization quotient through its unchanged magnitude calculation,
checked signed zero and the reconstruction clamp, and tested the
compatibility leads against the historical conversion.

C passed 30 vector tests, 12 benchmark-support tests and 35 downstream
vector tests. Build, strict workspace Clippy, formatting, both test-policy
validations, the 82-target registry and the unchanged integration inventory
passed. All three builds passed all 74 smoke cases. Smoke records matched
on result cardinality, cache behavior, access path, recall, fallback,
candidate and read counters, and tracked memory. The full workspace test
suite remains part of the final qualification after the crate passes.

```sh
cargo build --locked -p cassie-vector -p cassie-bench-support
cargo test --locked -p cassie-vector -p cassie-bench-support
cargo test --locked -p cassie-e2e --test vector_embeddings -- \
  exact_vector_cost:: vector_query_stability:: ann_candidate_exhaustion::
cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic
cargo fmt --all -- --check
cntryl-tools validate-tests -f crates/cassie-vector/src/lib.rs
cntryl-tools validate-tests -f crates/cassie-vector/src/normalized.rs
cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- check
cargo bench --locked -p cassie-vector -p cassie-e2e \
  --bench tier1_hotpath_vector_distance --bench tier2_subsystem_vector \
  --bench tier3_system_query --no-run --message-format=json-render-diagnostics
```
