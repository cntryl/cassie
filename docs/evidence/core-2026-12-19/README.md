# Core benchmark evidence

[Coverage and optimization targets](../../benchmark-coverage.md#core-optimization-targets)

| Comparison | Source and samples | Data |
| --- | --- | --- |
| Original A and checkpoint B | One default-profile run on each tree across all 173 workloads | [Baseline survey](baseline.csv) |
| Original A against checkpoint B | Six alternating pairs across 49 affected and control workloads | [Original comparison](original.csv) |
| Original A against checkpoint B on fresh executable paths | Six further pairs across all 34 subsystem workloads and two isolated controls | [Confirmation](confirmation.csv) |
| Checkpoint B against candidate C | Six alternating pairs across 21 isolated, 34 subsystem and 3 embedded workloads | [Candidate comparison](candidate.csv) |
| Checkpoint B against candidate C on fresh executable paths | Six further pairs across 25 targeted workloads | [Candidate confirmation](candidate-repeat.csv) |
| Catalog and cancellation controls | Six runs of each tree against the same four subsystem cases on fresh paths | [A to B](control-original.csv), [B to C](control-candidate.csv), [A to C](control-combined.csv) |
| Identifier kernels | Six pairs with the isolated catalog workload selection | [Catalog controls](catalog-kernels.csv) |

A is `fab45a35`. It restores `crates/cassie-core/src/request.rs` from
`3d764419` onto B (`dae5f795`). A, B and C used identical fixtures and benchmark source. C is
`3bcf14d2`, which adds the empty lease and text comparison changes. The request accounting revision in B came from `46ba6fa4`.

The runs used the locked dependencies, Rust 1.100.0, Cargo's bench profile,
and a macOS arm64 Apple M5 Pro host. Each pair ran through identical
executable paths and checked the binary hashes, features, operation units,
fixture shape and error counters. The embedded owner used memory storage,
the `local-dev-fallback-100k` deployment profile and disabled result caching.
Each default run recorded one warmup and five measured samples.

Times are nanoseconds per completed operation. The rate is completed
operations per second. Median and p95 columns summarize sample-level
time per operation, so the embedded p95 summarizes timed batch rates.
Repeated-pair columns report medians of the run summaries. Percentage changes
take the median of the individual paired changes. Negative latency changes
indicate faster execution. `mad_pp` is their median absolute deviation in
percentage points.

Peak bytes are the highest reported request accounting value. An empty peak
means the case does not supply a request tracker. RSS is the process
high-water mark, so earlier scenarios in the same owner can affect it.
Embedded cardinality and counters are per query. In the counted workloads,
the harness reports completions across the repetitions that make up a sample.

B's shared admission improvement was repeatable. On the fresh-path repeat,
128 overlapping leases improved 14.3%, 128 shared transfers improved 33.6%,
and the three-level 128-step lifecycle improved 20.0%. A produced some
noisy shared-transfer samples in both passes. All 12 pairs still favored B
and their recorded peaks agreed. The local 128-byte
lease measured within 1.1% on both runs. The initial four-value copy showed
a 7.9% slowdown. On fresh paths its median improved 2.7% with a 4.9
percentage-point deviation. The small copy result is inconclusive.

The two 1,024-value text cases in the initial survey help identify expensive
paths. Those individual measurements are useful for ranking costs. Use the
repeated comparisons for decisions about retaining an optimization.

## Optimization results

Keep both changes. Empty leases keep their tracker identity and release
behavior while skipping atomic admission for zero bytes. Text comparison
uses the same timestamp normalization on both operands and avoids allocating
copies when normalization borrows. The early shared admission changes in B
retain their benefits in C. Positive-sized shared leases stayed within 1.5%
of B at Tier 1 and in the 128-lease workload. Both findings support
keeping the shared-admission changes from B.

| Workload | B median | C median | Paired median change | Paired p95 change | C operations/s |
| --- | ---: | ---: | ---: | ---: | ---: |
| Empty local lease | 4.52 ns | 3.29 ns | -27.44% | -27.05% | 303,601,304.72 |
| Empty shared lease | 5.51 ns | 3.29 ns | -40.31% | -39.04% | 304,008,527.67 |
| Short text comparison | 25.97 ns | 4.31 ns | -83.33% | -82.98% | 232,079,131.20 |
| Long text comparison | 228.47 ns | 102.23 ns | -55.27% | -55.19% | 9,781,589.11 |
| Three-level lease lifecycle, 4 steps | 64.29 ns | 57.69 ns | -10.22% | -9.99% | 17,338,380.35 |
| Text extrema, 128 values | 8.65 µs | 3.28 µs | -62.77% | -63.27% | 304,523.06 |
| Text extrema, 1,024 values | 66.88 µs | 21.54 µs | -67.94% | -61.94% | 46,436.06 |
| Legacy timestamp extrema, 1,024 values | 49.31 µs | 32.48 µs | -35.48% | -31.97% | 30,794.24 |
| Embedded generated LIMIT | 50.08 µs | 50.07 µs | +0.02% | -0.55% | 19,971.32 |
| Embedded retained projection | 5.089 ms | 5.124 ms | +0.20% | +0.32% | 195.15 |
| Embedded text extrema | 106.700 ms | 101.630 ms | -4.85% | -5.09% | 9.84 |

Both lease kernels and both text comparison kernels met the 20% goal on all
six pairs. The 128-value text batch met the 10% goal with six gate-quality
pairs. The 1,024-value text batch improved 65.7% on fresh paths. Some samples
at that scale were noisy, so the 128-value result is the cleaner subsystem
comparison. The small nested lease lifecycle improved 9.9% on repeat, close
to the 10% goal. Its larger batch results were within observed variation.

The embedded extrema improved in all six pairs. Its 4.85% median improvement
fell 0.15 percentage points short of the 5% goal. The projection and LIMIT
medians changed by less than 1%. Result counts, fallback and cache behavior,
and the respective 51,625, 10,329,851 and 252,530,498-byte peaks agreed on all
embedded pairs.

### Slow and inconclusive cases

- The 128-lease shared batch measured 1.48% slower on the first comparison and
  0.20% slower on repeat. The short UTF-8 copy measured 0.65% slower on repeat.
  Shared transfer p95 rose 10.21% in the first comparison with one noisy C
  run, then 3.98% in the gate-quality repeat.
- Cancellation lifecycle measured 6.19% slower initially, 4.04% on repeat,
  and 4.33% in the three-tree control. Its median absolute deviation was
  2.69–3.97 percentage points. The candidate does not change the cancellation
  implementation. The observed times do not establish a repeatable slowdown
  above the 5% threshold.
- Catalog resolution with 1,024 names improved 4.13% in the first comparison
  and measured 7.39% slower on repeat. The three-tree control measured C 6.67%
  slower than B and 1.35% faster than A. The case only calls
  `scope::name_matches` and `RelationId::parse_canonical` and preserves the
  exact match set. Five isolated identifier cases ranged from 2.1% faster to
  1.7% slower across six pairs. On the subsystem binaries the direct lookup
  and relation parser have the same instruction sequences after normalizing
  addresses. Only linked addresses differ in `split_identifier_path`. The
  larger batch's filtered slowdown against B remains an environment-sensitive
  observation with no reproduced catalog kernel regression. Its exact cause
  remains unresolved. The 8- and 128-name catalog batches showed initial
  slowdowns of 6.41% and 6.06%. Both were within 3% on repeat and faster in
  the three-tree run.
- Core still spends time on large decimals, named-zone parsing and float to
  integer conversion. Those paths retain the measured baseline behavior.
  The current profiles identified stronger composed-workload opportunities in
  lease admission and text comparison.

## Correctness and review

The assembled candidate `3bcf14d2` has the unchanged benchmark fixtures
and three additional regression tests. The tests establish that an empty
lease still owns the same tracker across full budgets and later growth,
that an empty sibling retains the tracker after the original owners retire,
and that comparing normalized text matches the owned semantic key in both
directions. These are equivalence tests, so the optimization does not require
them to fail on B.

| Jev review question | Probability | Source check and result |
| --- | ---: | --- |
| Could skipping empty admission change current or peak bytes while a shared claim is pending? | 0.31 | Checked 31 combinations of used, admitted and budget bytes, including the limit and arithmetic boundaries. Zero does not change either charge. |
| Could it alter same-pool exposure accounting? | 0.34 and 0.35 | The same-pool view calls the unchanged local admission path. The exact combined diff preserves that route. |
| Could there be different ordering under a common Unicode prefix? | 0.34 | Checked 841 ordered fixture pairs against the owned representation. |
| Could malformed or overlong timestamp-like text ending in Z order differently? | 0.60 and 0.50 | Both operands use identical timestamp shaping. The 841-pair probe includes 74 comparisons that would fail a raw-string shortcut. |
| Could mixed string and scalar comparisons change type rank? | 0.32 | Only String/String uses the new path. The other match arms preserve the original key conversion. |

A test-name policy failure was fixed before the measured candidate. All
focused validation passed at `3bcf14d2`, including 275 unit tests, five
integration tests, strict workspace Clippy and all 173 smoke scenarios.
The smoke artifact checks confirmed operation counts, fixture registration,
result cardinality, cache state, fallback and observed memory.

```sh
cargo build --locked -p cassie-core -p cassie-bench-support
cargo test --locked -p cassie-core -p cassie-bench-support
cargo test --locked -p cassie-e2e --test sql_queries --test planner_controls -- \
  should_order_timestamps_with_mixed_utc_offsets_by_instant \
  should_order_text_arguments_in_conditional_extrema \
  should_admit_parameter_character_projection_given_changed_controls_when_padding_expands \
  should_reject_query_memory_above_remaining_budget \
  should_allow_memory_reservation_after_a_prior_reservation_is_dropped
cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic
cargo fmt --all -- --check
cntryl-tools validate-tests -f crates/cassie-core/src/request/tests.rs
cntryl-tools validate-tests -f crates/cassie-core/src/types/semantic.rs
cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- check
cargo bench --locked -p cassie-core -p cassie-e2e \
  --bench tier1_hotpath_request_controls --bench tier2_subsystem_core \
  --bench tier3_system_generated_sources --no-run --message-format=json-render-diagnostics
```

Run each compiled benchmark executable with `--bench`,
`CASSIE_STORAGE_MODE=memory` and `STRESS_PROFILE=smoke`. Set
`CASSIE_BENCH_DEPLOYMENT_PROFILE_ID=local-dev-fallback-100k` for the embedded
owner. The measurement command uses the same executable paths and fixtures
with `STRESS_PROFILE=default`.
