# Planner benchmark evidence

The [planner audit](../../benchmark-coverage.md#planner-audit) maps planner
operations to their callers and benchmark tiers. The two existing cases
cover one CTE mask and reorder a three-relation inner join. This pass adds
17 isolated cases, 17 composed plans, and two embedded workloads.

## Build and measurement

Baseline A `a7dfcf02` restores `optimizer.rs` from `3d764419`, with the
current separate tests. B `1ad43f55` uses the existing change from
`46ba6fa4` that moves
flattened collection leaves into the reordered tree. Fixtures and code in
accepted upstream crates match, including the published Midge 0.11.2
dependency. Timing used Rust 1.100.0 on an Apple M5 Pro with macOS
27.3. Each comparison uses matched release profiles and features.

Default-profile runs pair matched executable paths and alternate the
side that runs first. The paired changes use the median of within-pair
changes. The p95 summarizes sample-average latencies per logical
operation. Process RSS is a high-water mark. Accounted query memory and
storage observations use the applicable benchmark request scope.

## Workloads

Tier 1 measures CTE liveness and memory controls, bound and predicate
admission, scalar and partial index shapes, and bounded adaptive choices.
Tier 2 measures complete logical and physical plans, including operator
eligibility, indexes with and without usable statistics, and exhaustive
and greedy join ordering. Exact join fixtures include selected orders,
whole `ON` placement, and a legality control. The earlier three-relation
case retains its original workload and operation count.

The embedded workloads use a 100,000-row fact table and four dimension
tables with 64, 32, 16 and eight rows, totaling 100,120 rows. Statistics
are rebuilt and checked before timing. The registry counts the 100,000
primary fact rows. Separate artifact parameters record the four dimension
counts and the 120 additional rows. The SQL submits the fact table
first and the oracle verifies that planning chooses the reverse order.
Plain EXPLAIN compiles directly. A SELECT with the same join shape
clears the plan cache in untimed setup and checks exactly one miss per
query, with result caching disabled. The measured engine starts fresh
after EXPLAIN and query results have been verified on a separate fixture.
Each successful SELECT returns eight rows and checks runtime join
strategy, operation counters and accounted memory. Query execution has
its own join path evidence alongside the planner's selected operator.
The full join hit the fixture's initial 128 MiB and 512 MiB request caps
at attempted reservations of 134,218,654 and 566,965,694 bytes. The paired
fixture specifies a 2 GiB request budget on both builds through the
`planner_materialized_join_2g` profile. The SQL and rows match those
earlier attempts. Both builds completed smoke with a tracked query peak
of 877,620,146 bytes for the SELECT and 12,023 bytes for EXPLAIN. The
SELECT visited 100,144 candidates, ran four merge joins, reported five
runtime storage reads and returned eight rows. Both cases recorded zero
result-cache hits and runtime fallbacks.

## Original comparison

The [default survey](baseline.csv) ran all 38 scenarios. Its largest
planner-only operation was the eight-relation exhaustive search at
7.27 ms on B, compared with 138 µs for physical planning across a wide
scalar index inventory and 77.74 µs for the connected six-relation join.
The empty CTE mask and constant-bound kernel have diagnostic timing
trust. Both A embedded summaries in this first pair were noisy, so the
survey provides coverage evidence and the alternating comparisons below
carry the timing decision.

The [original comparison](original.csv) ran 15 cases in six alternating
pairs. Both embedded cases achieved acceptable timing quality in all
six pairs. The copy removal has a small directional gain in the local
three-way cases. It remains in the candidate's build. The original
comparison gives it no material latency credit.

| Workload | A median | B median | Paired median change | p95 change |
| --- | ---: | ---: | ---: | ---: |
| Inherited three-relation join | 3.237 µs | 3.142 µs | −2.85% | −4.31% |
| Selective three-relation join | 2.773 µs | 2.685 µs | −2.73% | −2.27% |
| Six connected inputs | 88.365 µs | 89.047 µs | +0.28% | +1.87% |
| Six inputs with deferred ON | 78.339 µs | 78.136 µs | +0.47% | +0.81% |
| Eight inputs, exact search | 7.096 ms | 7.168 ms | +0.96% | +1.78% |
| Nine inputs, greedy | 10.581 µs | 10.397 µs | −1.69% | −0.97% |
| Cold EXPLAIN | 5.657 ms | 5.612 ms | −1.78% | −1.85% |
| Cold SELECT | 204.222 ms | 205.653 ms | +0.54% | +0.32% |

The [isolated repeat](original-controls.csv) put the inherited three-way
change at −4.93% across five faster pairs and the selective three-way
change at −6.89% across four faster pairs. The unchanged three-input
legality control moved −0.40% and −2.36% at median and p95 on repeat.
The empty CTE mask remained diagnostic and moved +1.36% at the median.

## Candidate selection

Five-second stack samples on B put 3,144 top frames in predicate
readiness and 500 in prefix extension for the eight-input case, and
2,402 and 537 in those functions for the six-connected case. The
eight-input case spent 397 more top frames in permutation traversal.
Other samples show allocation and expression formatting in the wide
scalar-index case, and identifier normalization and waiting threads
in cold EXPLAIN.

The first proposed bound would compare the running prefix cost with the
best full cost. The timed six- and eight-input row-only targets have no usable
distinct-count reductions. Every full order contributes the same full
row product, which exceeds all unfinished prefix totals. This rules out
the proposed bound for the targeted inputs before production changes.
Jev selected the exact row-count calculation instead (0.96).

With positive row counts and no usable equality divisors, swapping an
adjacent descending pair lowers one term in the mathematical sum of
prefix products. The later terms are identical. Ascending row counts
therefore minimize the finite cost. Equal counts use the existing
lexical label and input-order ties. If the minimum reaches `u128::MAX`,
every old score equals that cap and the lexical and input-order ties
decide the winner. All ON expressions still flow through the same
tree rebuild. The shortcut applies only at five to eight inputs with
empty resolved equality lists. The other exact and greedy cases keep
their existing scoring paths.

The [preregistered targets](../../benchmark-coverage.md#planner-optimization-targets)
require at least 25% lower median for the two six-input cases and 50%
for eight inputs. The embedded workload has hydrated distinct counts
on its join keys and serves as a control for the ordinary selective
search and end-to-end execution.

The test-first commit `dd01831f` added four probes for skipped prefix
scoring, deterministic label and input order, finite costs beside
overflowing permutations, an exact maximum cost, and selective deferred
ON placement. The independent review compared the chosen indices over
more than 500,000 permutations. The exact-maximum case distinguishes
an all-tied score from a winning finite row order.

## Candidate results and controls

Candidate C `5e06ba59` applies the direct row-count order. The [main B/C
comparison](candidate.csv) ran 26 scenarios in six alternating pairs.
All three target shapes were faster in every pair. The six-connected
case had three noisy C summaries. The eight-input case had one noisy
summary on each build.

| Workload | B median | C median | Paired median change | p95 change |
| --- | ---: | ---: | ---: | ---: |
| Six connected inputs | 87.34 µs | 4.74 µs | −94.57% | −93.54% |
| Six inputs with deferred ON | 77.43 µs | 4.85 µs | −93.73% | −93.78% |
| Eight inputs, exact search | 7.154 ms | 6.77 µs | −99.91% | −99.90% |
| Cold EXPLAIN | 5.842 ms | 5.654 ms | −3.64% | −4.35% |
| Cold SELECT | 209.856 ms | 206.947 ms | −1.60% | −2.01% |

The [B/C survey](candidate-survey.csv) also ran all 38 scenarios once.
The main run put several unchanged controls above the 5% threshold.
In a [fresh run of the controls](candidate-controls.csv) without the
optimized workloads in the same process, the nine-input greedy case
moved +1.13% median and +2.42% p95, compared with +16.88% and +21.69%
in the main run. The selective three-input case moved +0.65% and
+2.00%. The ineligible join, three logical cases and broad physical
controls also returned to a median movement below 5%. The unchanged
aggregate refusal had +4.87% p95 in the main run and +12.14% in the
control run, with one noisy C summary in each. Its
[isolated repeat](candidate-aggregate-controls.csv) measured +5.27%
p95 and +0.08% median, with three faster and three slower p95 pairs.
The remaining tail variability is unresolved.

The [first target repeat](candidate-target-controls.csv) measured the
six-connected case at 5.54 µs on C, with all six C summaries noisy.
The six-deferred case had one noisy C summary and the eight-input
case met gate timing quality on both sides. The measured batches used
four plans for each six-input case and one plan for eight inputs.
The retained benchmark follow-up increases those counts to 256, 256
and 64 respectively on matched A/B/C builds, preserving one plan as
the operation and all input data and independent checks.

## Comparison with the original planner

The [A/C comparison](final.csv) reran 15 cases in six alternating
pairs at the original batch sizes. The cold EXPLAIN moved −0.21% at the
paired median and −0.06% at p95, with one noisy summary per build.
The cold SELECT moved −0.68% at the paired median and −0.99% at p95.
Its median fell from 204.828 to 203.982 ms. Both returned identical
results and reported the same paths, counters and peak query memory.

The original batch comparison put the eight-input search at 7.077 ms
on A and 6.50 µs on C. The six-connected case had four noisy C
summaries. The separate longer-batch comparisons use A2 `1e1dba35`,
B2 `7ac6d88d` and C2 `adf25c36`, with the same three-line cadence
delta on each source. Their release binaries were built with the
same 68 Tier 2 compiler profiles.

The [longer B2/C2 comparison](candidate-cadence.csv) measured median
improvements of 93.85%, 93.46% and 99.93%, respectively, in the
three target cases. C2 met all three absolute goals in all six pairs.
The [longer A2/C2 comparison](final-cadence.csv) found similar gains.
All 72 summaries across both comparisons achieved gate timing trust.

| Workload | A2 median | C2 median | Paired median change | p95 change |
| --- | ---: | ---: | ---: | ---: |
| Six connected inputs | 73.13 µs | 4.59 µs | −93.73% | −93.95% |
| Six inputs with deferred ON | 64.25 µs | 4.33 µs | −93.27% | −93.20% |
| Eight inputs, exact search | 6.737 ms | 5.07 µs | −99.92% | −99.92% |

The short-batch A/C run showed +12.95% median and +15.18% p95 for
the unchanged greedy path and +20.26% and +19.77% for the ineligible
outer join. In [fresh A/C controls](final-controls.csv) without the
targeted cases, the greedy path moved −2.94% median and −4.67% p95.
The ineligible path moved −2.07% and +2.01%. The empty CTE mask
remained diagnostic. The cold EXPLAIN repeat had acceptable quality
in all pairs and moved −0.14% median and −0.71% p95. The observed
differences across control contexts are retained in the CSVs.

The candidate remains on the branch because it preserves the exact
plan choices and clears the three measured targets. The two embedded
guards show the cost of planning and materialized execution under the
same hydrated statistics, result shape and request accounting.

## Validation

B passed 179 focused tests. C and the final cadence commit passed 183
each, including 28 planner tests, 12 benchmark-support tests and 143
planner-control integration tests. Both optimized source checkpoints
passed strict workspace Clippy, formatting, the touched-test policy,
the 82-target benchmark registry and the inventory checks.

The primary A/B/C builds matched 474 compiled target and feature
profiles. The three supplemental Tier 2 builds matched 68 compiler
profiles. All 38 primary smoke cases passed on A, B, C and C2, and all
18 Tier 2 case contracts passed on A2, B2 and C2. These checks include
paired fixture identity, result cardinality, cache policy and measured
query memory. Independent artifact review matched 164 report rows to
1,208 default summaries and checked 206 smoke summaries. The benchmark
registry's unit gate required the fixture declaration to count fact
rows separately from dimension rows. Strict Clippy caught
one empty-string assertion that now reports the actual value on failure.

```sh
cargo build --locked -p cassie-planner -p cassie-bench-support
cargo test --locked -p cassie-planner -p cassie-bench-support
cargo test --locked -p cassie-e2e --test planner_controls
cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic
cargo fmt --all -- --check
cntryl-tools validate-tests -f crates/cassie-planner/src/optimizer/tests.rs
cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- check
cargo bench --locked -p cassie-planner -p cassie-e2e --bench tier1_hotpath_planner --bench tier2_subsystem_planner --bench tier3_system_query --no-run --message-format=json-render-diagnostics
cargo bench --locked -p cassie-planner --bench tier2_subsystem_planner --no-run --message-format=json-render-diagnostics
```

Smoke used the staged owner binaries and `STRESS_PROFILE=smoke`.
The embedded owner used
`--workload 'planner_cold_explain planner_cold_join_query'`,
memory Midge, and disabled result caching. The longer-batch comparison
filtered the same three join workloads on each build.

Work pauses at the planner checkpoint before `cassie-search`. The
complete ordered workspace validation and PostgreSQL 19 comparison
follow the crate sequence.
