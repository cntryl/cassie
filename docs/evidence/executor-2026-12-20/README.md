# Executor benchmark evidence

This checkpoint covers executor validity, integer lanes, ordered merge
walking, bounded retrieval, NUMERIC sort-key construction, and their SQL
callers. The audit identifies the operator functions measured here and
the surrounding engine workloads. [Executor audit](../../benchmark-coverage.md#executor-audit) · [PR #1952](https://github.com/cntryl/cassie/pull/1952)

## Build and fixtures

A restores the production validity implementation from `3d764419`. B
retains the word-at-a-time packing from `46ba6fa4`. All previously
accepted crates, dependency features, published Midge 0.11.2, bench
fixtures and compiler profiles stay fixed. Measurements use Rust
1.100.0 on an Apple M5 Pro under macOS 27.3. Six alternating pairs run
from matched executable paths. The percentage changes are medians of
within-pair differences. P95 is normalized per logical operation from
measured samples. Process RSS and accounted request memory are separate
measurements.

The 24-case comparison retains two inherited executor cases and two
existing typed SQL cases. It adds 19 focused executor cases and a skewed
SQL join. The new validity cases check reference bitmap words,
homogeneous representations, word boundaries and malformed tail bits.
The integer pipelines construct the validity before the fold and check
logical order, physical selection and first callback error independently.
The merge cases check traversal, equal-run multiplicity and two directions
of skew. Ranked top-k checks signed zero and ties against a total order,
and NUMERIC sort keys exercise cancellation and tracked memory refusal.

The reused nullable SQL workloads run through the 100,000-row heap arm of
the typed primitive owner. Its independent preflight captures native heap
lanes with numeric and Boolean values, followed by a completed aggregate.
The nullable heap lane producer emits Flags when it sees a NULL. The
predicate removes NULL integers before the aggregate walk. The focused
integer pipeline exercises visiting a selection that includes NULLs.
The primitive owner's preflight reads from its timed fixture and can warm
the lane cache, which matches its existing measurement policy.

The skewed SQL join uses a separate disposable preflight. It joins
100,000 distinct probe keys against 512 rows at key 8,192, returns the
512 tags in order and records the actual merge operator. The plan
reports runtime_join with runtime-join-required because the engine must
choose the physical read over instantiated inputs. The runtime counter
distinguishes the completed merge from a runtime fallback. The timed
fixture starts without a join warmup from the preflight, disables result
caching and invalidates its plan cache outside each timed statement.

## Historical comparison

The current word-at-a-time builder improved larger mixed flag
shapes in the paired comparison. The three-flag case slowed in
every pair. Both nullable heap queries completed their typed
aggregates over exactly the same inputs. The two merge fixtures
provide independent join controls for the historical patch.
[24-case survey](baseline.csv) · [Six-pair historical comparison](original.csv)

| Workload | Original A | Current B | Paired median | Paired p95 |
| --- | ---: | ---: | ---: | ---: |
| Mixed bitmap, 2,048 flags | 2.086 µs | 0.365 µs | −82.51% | −82.51% |
| Three mixed flags | 9.640 ns | 11.328 ns | +17.17% | +17.39% |
| Sparse bitmap, 2,048 flags | 519.631 ns | 391.714 ns | −24.75% | −24.55% |
| Clustered bitmap, 2,048 flags | 1.479 µs | 0.453 µs | −69.42% | −68.75% |
| Integer pipeline, gapped selection | 2.881 µs | 0.848 µs | −70.56% | −70.20% |
| Integer pipeline, duplicate selection | 5.518 µs | 3.553 µs | −36.30% | −36.91% |
| Skewed merge walk | 273.950 µs | 273.094 µs | −0.60% | −0.15% |
| Embedded skewed merge | 168.404 ms | 168.284 ms | −0.07% | −0.01% |
| Nullable typed heap, IS TRUE | 3.990 ms | 3.745 ms | −6.22% | −6.15% |
| Nullable typed heap, IS NOT FALSE | 4.641 ms | 4.399 ms | −5.28% | −4.60% |

The first NUMERIC sort-key survey showed a 15.57% increase. Its
fresh six-pair control with 15 samples per run moved +0.97% at
the median and −0.13% at p95. Balanced merge and the all-NULL
integer fold also stayed within the guard in the six-pair comparison.
[NUMERIC sort-key control](original-controls.csv)

## Candidate selection

The sparse bitmap profile puts 3,462 top frames in the loop
that builds the word vector. The skewed merge profile puts
3,789 in the benchmark closure that includes the inlined merge
walk. The SQL fixture has 8,192 lower distinct keys before a
512-row duplicate run. The original walk inspects the full
stationary run on each lower key, adding 4,194,304 repeated
key reads before the match.

Jev chose portable eight-flag gathering at 0.89 and locating
only the merge runs being advanced at 0.70. The flag gather
forms explicit little-endian bytes from Boolean values and
retains lane order and tail bounds. The short form classifies
the three output representations from a single small word.
The merge step still compares both cursor keys and finds
both run ends for equal keys. Unequal steps read the run
boundary only on the side they advance.
[Preregistered targets](../../benchmark-coverage.md#executor-optimization-targets)

Independent probes matched all 256 octets, 255 small flag
patterns, 18,721 single-set lane positions and 254,016
sorted cursor pairs. The regression tests assert output
words, partial tails, checked cursor domains, SQL NULL-key
comparisons and exact key visits on the stationary side.

## Candidate measurements

| Workload | Current B | Final C | Paired median | Paired p95 |
| --- | ---: | ---: | ---: | ---: |
| Mixed bitmap, 2,048 flags | 365.379 ns | 42.946 ns | −88.27% | −88.26% |
| Sparse bitmap, 2,048 flags | 394.243 ns | 69.273 ns | −82.34% | −82.29% |
| Clustered bitmap, 2,048 flags | 450.689 ns | 130.943 ns | −71.31% | −70.97% |
| Three mixed flags | 11.293 ns | 8.103 ns | −29.42% | −30.03% |
| Integer pipeline, gapped selection | 853.355 ns | 507.648 ns | −41.21% | −42.17% |
| Interleaved merge walk | 220.383 ns | 122.398 ns | −44.51% | −44.93% |
| Skewed merge walk, 2,048 input rows | 274.182 µs | 1.200 µs | −99.56% | −99.57% |
| Embedded skewed merge, 100,000 probe rows | 170.051 ms | 162.224 ms | −4.09% | −4.24% |
| Nullable typed heap, IS TRUE | 3.744 ms | 3.699 ms | −1.04% | −3.03% |
| Nullable typed heap, IS NOT FALSE | 4.399 ms | 4.380 ms | −0.74% | +0.91% |

| Workload | Original A | Final C | Paired median | Paired p95 |
| --- | ---: | ---: | ---: | ---: |
| Three mixed flags | 9.645 ns | 8.068 ns | −15.51% | −15.43% |

All four kernel targets passed. The three-flag case beat the
original on both median and p95 in the direct comparison.
The skewed SQL merge was faster in all six pairs, with a
4.09% paired median reduction and 4.24% paired p95 reduction.
Its final median of 162.224 ms missed the 156.504 ms target.
A separate five-second sample of the SQL benchmark found
allocation, identifier normalization, memory copying, row
qualification, and storage cursor work in the remaining
execution. The profile was diagnostic and was excluded from
the paired measurements. The merge optimization removes the
repeated run reads while retaining the large SQL input and
result path.

The typed heap queries stayed inside the regression guard.
The selected-sum and all-null-fold readings flagged in the
survey cleared the guard in six fresh 15-sample pairs.
The controlled NUMERIC sort measured −0.93% paired median
and +0.93% paired p95 on the same repeat. The initial paired
all-valid bitmap median was +5.46% with a 6.85 percentage-point
median absolute deviation. A fresh 15-sample repeat measured
−13.41% paired median and −12.84% p95. All-null flags measured
+0.51% median and −0.37% p95 on the repeat. Both stayed inside
the regression guard.

[Default survey](candidate-survey.csv) ·
[Paired candidate runs](candidate.csv) ·
[Three flags versus original](tiny-original.csv) ·
[Fresh subsystem controls](candidate-control-survey.csv) ·
[Homogeneous bitmap controls](candidate-control-replicas.csv)

## Qualification

Exact candidate `3862e1b9` passed 2,763 focused tests, including
the six bitmap and merge regressions that were authored before
implementation. Source review verified the test-first sequence.
Rust execution was deferred to the integrated candidate, so the
test-only commit has no observed failure transcript. The baseline
benchmark inputs, timed cases and
compiler settings matched. All 24 smoke contracts and 475
compiler profiles agreed across the three builds. These are
local Cassie measurements.

The two typed heap workloads each provided 391 native lane
batches and 100,000 numeric and Boolean lanes. The aggregate
selected 15,121 inputs for IS TRUE and 30,288 for IS NOT FALSE,
with 36,088 tracked query bytes at peak. The skewed merge had
100,512 input candidates and 512 output rows, with 704,889,411
tracked query bytes at peak. These observations match across
the builds.

```sh
cargo build --locked -p cassie-executor -p cassie-bench-support
cargo test --locked -p cassie-executor -p cassie-bench-support
cargo test --locked -p cassie-e2e --test executor --test analytics --test columnar_surface --test query_scan_controls --test sql_queries
cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic
cargo fmt --all -- --check
cntryl-tools validate-tests -f crates/cassie-executor/src/validity.rs
cntryl-tools validate-tests -f crates/cassie-executor/src/join/merge_plan.rs
cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- check
cargo bench --locked -p cassie-executor -p cassie-e2e --bench tier1_hotpath_executor --bench tier2_subsystem_executor_crate --bench tier3_system_typed_primitive --bench tier3_system_query --no-run --message-format=json-render-diagnostics
```

The final source candidate also passed the complete ordered workspace
build, tests, strict pedantic Clippy, formatting and test policy
checks. The 81 default test suites passed 18,196 tests. The three
benchmark support suites passed another 12, for 18,208 in all with
zero failures or ignored tests. Test policy passed for 37 changed
test-bearing files and the benchmark registry reported 82 owners.

The supplemental generated-inventory check exited 1 on 27 stale
documents. Its inputs match both the previous crate checkpoint
`d948af17` and the main branch merge base `a1ac0ee1`. The regenerated
preview finds five previously added test declarations and five
static registrations missing from those documents, with all six
inventory integrity error lists empty. The unrelated generated
documents are outside this executor pass.

```sh
cargo build --locked --bin cassie
cargo test --locked
cargo test --locked -p cassie-bench-support
cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic
cargo fmt --all -- --check
cntryl-tools validate-tests -f <each-of-37-changed-test-bearing-files>
cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- check
target/assembly-line/executor-pass/inventory-venv/bin/python tools/test_inventory.py --check
git diff --check a1ac0ee1 3862e1b9
```

The PostgreSQL 19 comparison follows the executor review.
