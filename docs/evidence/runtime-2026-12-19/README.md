# Runtime benchmark evidence

The [coverage matrix](../../benchmark-coverage.md#runtime-audit) records
runtime ownership and case selection. The [baseline survey](baseline.csv)
covers 137 cases on each build. These comprise 47 isolated kernels, 68 runtime
subsystem cases, five embedded queries, and 17 existing engine subsystem
cases. This adds 46 isolated kernels, 67 runtime subsystem cases, and two
embedded queries. The default profile labelled all 274 case results acceptable.

## Compared source

- **A** `2fecd6c9` restores the original
  `crates/cassie-runtime/src/result/rendering.rs` from `3d764419`.
- **B** `bfc7c9d5` keeps the rendering code from `46ba6fa4`, which checks
  interruption for every input value and skips the empty rendering lease.
- Both include the accepted core implementation and identical runtime
  benchmark code. All 476 build-target profiles and feature lists matched.

A and B passed the release-build smoke checks for every case. Numeric
projection returned 1,024 expected rows as NUMERIC OID 1700. The JSONB
projection returned 128 canonical results, including last-wins duplicate
keys and the nested array. Their request peaks were 2,964,130 and
1,257,229 bytes on both builds. The existing `execution_result_cache_hit`
case recorded 8,192 hits for its 8,192 completed lookups per sample. The
other cases ran with engine result caching disabled.

## Reading the timings

Measurements used an Apple M5 Pro, macOS arm64, Rust 1.100.0 and the locked
dependencies. Matched executables ran at identical paths. The embedded cases
used in-memory Midge under the `local-dev-fallback-100k` profile. The
default profile uses one warmup and five measured samples. Median and p95
are the sample-level time per completed operation in nanoseconds. The
embedded p95 describes per-query rates over fixed-duration batches.
Throughput is completed operations per second. The reported percentage
change takes the median of the changes within paired runs. Negative latency
changes indicate improvement.

`peak` is the maximum recorded request charge across the paired runs. A zero
entry can mean no request tracker was attached to the workload. RSS is a
process high-water mark and can include earlier cases in the benchmark owner.
Compiler artifacts, commands, raw logs and the full sample reports are
retained in the workspace at `target/assembly-line/runtime-pass`.

## Profile and selection

The largest surveyed runtime batch was JSONB object keys at 6.41 ms for
1,024 documents. The same-scale JSONB canonicalization and owned document
batches took 3.52 ms and 3.48 ms. Those composed costs include parsing,
ownership and output. The isolated recently used cache lookup at 175 ns was
nearly three times the 59 ns oldest lookup, consistent with the forward
recency scan. An eight-second stack sample of the isolated cache cases
captured `ExecutionResultCache::lookup` and `touch`, with `touch` present
in 1,078 samples beneath one cache lookup stack. The
[targets](../../benchmark-coverage.md#runtime-optimization-targets) were set
before the candidate change.

## Original rendering optimization

The [paired comparison](original.csv) repeats 21 exercised cases from the
main survey over six alternating pairs. The [rendering variants](render-variants.csv)
repeat 15 distinct plain, typed and mixed result workloads across widths
and row counts. The old result fixture improved 4.19% against the original
implementation in the first set, with four faster pairs and 4.16 percentage
points of median absolute deviation. This falls within the observed
variation. The first focused run ranged from 3.26% faster for large mixed
plain rows to 7.67% slower for the eight-row numeric case. Embedded median
changes were all below 1%, and tracked memory and result counts agreed.
The refusal diagnostic took 9.03% longer at the median and 7.72% at p95
in the first comparison. Its median improved 2.20% on the fresh repeat.

A [fresh-path confirmation](render-confirm.csv) repeated 18 rendering and
related cases. The old result fixture improved 4.02% with five faster
pairs, compared with 2.24 percentage points of median absolute deviation.
The broader plain workloads ranged from 2.26% faster to 2.96% slower on
repeat. Typed rendering results were mixed. That evidence does not support
keeping the separate runtime admission shortcut. The final variant restores
the original runtime rendering behavior atop the accepted core implementation.
The plain-row test still checks every interruption boundary and verifies
zero charged bytes on the same tracker.

## Cache candidate

C (`1d0f016d`) changes only recency handling in production, returning
immediately if the requested key is already the most recently used. Its
[comparison with B](cache-only.csv) isolates the cache change before the
rendering restoration. The repeated 128-entry recent lookup improved 66.65%,
the existing engine result-cache lookup improved 94.80%, and the mixed
population, read and eviction workload improved 15.55%. Each won all six
pairs. The oldest lookup changed by +0.23% and misses improved 2.90%, both
below the materiality threshold. This is cache lookup latency measured within
the runtime and engine data structures. The 128-row wide plain rendering
control's p95 rose 5.20% in this comparison. The final source recorded
−0.67% at p95, then +2.10% on the fresh repeat.

## Final runtime results

[Final source D](final.csv) keeps the cache shortcut and restores original
runtime rendering. Each row shows six alternating pairs against A. The
latency columns show the median of run medians. Percentage changes are
paired, so they can differ from the ratios of those latency columns.

| Workload | A median | D median | Median change | p95 change | Throughput change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Recent cache hit, 128 entries | 162.63 ns | 54.23 ns | −66.61% | −66.80% | +199.54% |
| Warm engine result-cache lookup, 1,024 entries | 757.48 ns | 40.31 ns | −94.68% | −94.68% | +1,779.41% |
| Mixed cache lifecycle, 128 entries | 85.87 µs | 73.84 µs | −14.85% | −15.72% | +17.47% |
| Single-entry cache hit | 57.13 ns | 54.02 ns | −5.35% | −5.36% | +5.66% |
| Oldest cache hit, 128 entries | 58.43 ns | 59.08 ns | +0.79% | +1.13% | −0.78% |
| Cache miss | 32.69 ns | 32.10 ns | −1.74% | −2.94% | +1.77% |
| Capacity cycle, 128 entries | 54.15 µs | 52.80 µs | −2.34% | −3.81% | +2.40% |
| Reclaim cycle, 128 entries | 51.28 µs | 51.35 µs | +0.62% | +1.25% | −0.62% |
| Wide plain result, 8 rows, per row | 658.98 ns | 660.40 ns | +3.07% | +2.80% | −2.98% |
| Numeric render, 8 rows, per row | 225.67 ns | 244.49 ns | +3.67% | +4.64% | −3.38% |
| Embedded retained projection | 5.168 ms | 5.159 ms | −0.45% | −0.12% | +0.46% |
| Embedded native numeric projection | 1.544 ms | 1.550 ms | +0.12% | +0.42% | −0.12% |

Recent hits, the warm engine lookup, and the mixed lifecycle exceeded the
30%, 50%, and 10% targets respectively. All three won six of six pairs and
exceeded twice their median absolute deviation. The engine lookup case
uses prebuilt cache keys and counts one row per lookup. The embedded
projections time actual SQL execution with result caching disabled.

The [fresh controls](final-controls.csv) repeated 12 cases for six pairs.
The oldest cache hit was 0.69% faster on repeat. Median latency for the
eight-row numeric case changed by −0.04% on repeat, and eight wide plain
rows changed by +0.95%. The widest measured slowdown on repeat was
+2.17% for 128 wide plain rows, with p95 up 2.10%. No paired median or
p95 slowdown exceeded the 5% investigation threshold on the final build.
One run each for warm plan hits, legacy materialization, and plain mixed
rows at sizes 8 and 128 was classified noisy. The fresh repeats for all
three rendering controls were acceptable and below the threshold. The warm
plan-hit comparison changed +0.59% at the median and −0.22% at p95.

All 137 final smoke cases matched A in fixture shape, result cardinality,
access path, fallback, cache counters and tracked request peak. The paired
timings also agreed on cardinality, recorded workload counters and per-pair
tracked peaks. The retained projection peaked at 10,329,851 bytes and the
mixed cache workload at 187,664 bytes. JSONB conversion remains measured
coverage, with no production change selected for it in this pass.

## Validation and review

The final source is `75043260`. Its rendering production code matches A
exactly, and the earlier plain-row regression now verifies zero-byte lease
ownership. The new cache eviction regression was authored before the shortcut.
It checks matching cache identities, repeated ordinary and controlled hits,
promotion of an older entry, exact eviction, and retirement of both budgets.
These are equivalence tests. No failing baseline execution was claimed.

| Jev review concern | Probability | Check |
| --- | ---: | --- |
| Could passing through reclaim and reacquisition touch the wrong resident? | 0.33 | The original pinned result remains the returned payload. The queue operation still uses the exact key after reacquisition. |
| Could replacing the same cache key during admission change eviction order? | 0.63 | The source review modeled 425,430 reacquisition cases including replacements and empty queues. The shortcut and original touch produced the same order. |
| Do repeated oldest-entry lookups lose their intended position as the queue rotates? | 0.47 | An ordered-map probe verified the oldest case through two successive 2,048-lookup samples. |
| Could the newest-entry comparison slow older hits? | 0.55 | The change adds one comparison in the oldest case. The paired median changed +0.23% in B to C and +0.79% in A to D, then −0.69% in the fresh repeat. |
| Could restoring the zero-byte lease change the request's tracked bytes? | 0.33 | The core zero-byte fast path and 285 boundary-model cases confirmed the charge and peak remain unchanged. |

The focused build, 348 tests, strict workspace Clippy, formatting, both
test-file policy checks and the 82-target registry check passed on D.
The earlier lint failures were confined to benchmark syntax and a boxed
fixture return. They were repaired before recording any comparison.

```sh
cargo build --locked -p cassie-runtime -p cassie-bench-support
cargo test --locked -p cassie-runtime -p cassie-bench-support
cargo test --locked -p cassie-e2e --test sql_queries --test planner_controls -- \
  should_preserve_exact_numeric_series_scale_during_advancement \
  should_preserve_json_real_negative_zero_while_canonicalizing_jsonb \
  should_isolate_execution_results_given_different_session_settings \
  should_reject_oversized_cache_entries \
  should_evict_least_recently_used_result
cargo test --locked -p cassie-engine --lib -- runtime::cache_state::
cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic
cargo fmt --all -- --check
cntryl-tools validate-tests -f crates/cassie-runtime/src/cache/tests.rs
cntryl-tools validate-tests -f crates/cassie-runtime/src/result/rendering.rs
cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- check
cargo bench --locked -p cassie-runtime -p cassie-e2e -p cassie-engine \
  --bench tier1_hotpath_runtime --bench tier2_subsystem_runtime \
  --bench tier3_system_generated_sources --bench tier2_subsystem_plan_cache \
  --bench tier2_subsystem_statement_pipeline --no-run --message-format=json-render-diagnostics
```

Run the compiled executables with `--bench`, `CASSIE_STORAGE_MODE=memory`
and the chosen `STRESS_PROFILE`. For Tier 3 set
`CASSIE_BENCH_DEPLOYMENT_PROFILE_ID=local-dev-fallback-100k`.
