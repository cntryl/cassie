# Query Execution Architecture: Assessment and Target

Status: **Proposal** (2026-12-13), under the owner direction that Cassie is
correctness first and invests in the architecture needed for correctness *and*
performance, not in fast paths for a subset of benchmark queries. Tracking:
[#1864](https://github.com/cntryl/cassie/issues/1864). This document selects no
public API, persistent format or SQL behavior change. Feature status stays with
[Feature Support](feature-support.md); the typed representation laws stay with
the [typed batch contract](typed-batch-contract.md).

The PostgreSQL comparison queries in #1864 are a measuring stick for this work,
not its target: a change qualifies when it improves a general mechanism.

## 1. Current architecture (source-backed, `perf/typed-join-output` at `d73fffa0f`)

### Two data models

- **Rows.** The general pipeline (`executor/execution/source.rs`
  `execute_source_query_with_outer_row`) moves `Vec<Batch>` of `BatchRow`
  (`executor/batch.rs`). Each row owns its column names as `String`s, an alias
  list, a lazily built name lookup, optional data types and two memory-owner
  `Arc`s. Filter, aggregate, window, sort and projection phases evaluate
  expressions row by row (`filter::row_matches_in_context` builds an
  `EvaluationMemory` per row).
- **Typed batches.** `executor/typed_batch` (about 3,400 lines) and
  `aggregate_exec/typed*` (about 3,800 lines) implement the private
  [typed batch contract](typed-batch-contract.md): column lanes, selection,
  native integer/Boolean kernels, a hash join and grouped aggregation. Storage
  can now decode heap rows straight into lanes (`streaming_scans/typed_lanes.rs`).

The executor is about 212,000 lines; the typed side is a small, specialized part
of it.

### Dispatch by cascade, not by plan

A SELECT is executed by trying specialized executors in a fixed order until one
accepts:

1. the access-path registry in `dispatch.rs` (indexed top-k, scalar index reads,
   analytical projections, ...);
2. the source chain in `source.rs` (materialized view, graph count,
   `source_pull`, column-batch aggregate, typed aggregate, star groups);
3. the source loading chain in `source_vector_exact.rs` (candidate batches,
   selective indexed join, indexed join chain, scans);
4. the row phases.

There are about 30 `try_execute*` entry points. Each re-derives its own
eligibility from the logical plan and declines to the next. The physical planner
(`planner/physical`, with cardinality statistics, histograms and a cost module)
drives only single-table index routes (`preferred_access_path_route`). Join and
aggregate paths re-decide access with local constants (for example
`POINT_READ_SCAN_RATIO = 64` in the join chain).

### Controls and accounting at row/value granularity

About 1,800 call sites check cancellation or the deadline; many sit inside
per-row or per-value loops, and each deadline check reads the clock. Memory is
reserved per value in many operators. The
[performance contract](performance-contracts.md#cancellation-and-parallel-work)
only requires checks at batch boundaries and inside long-running operators.

## 2. Consequences (measured, in-process tier 3)

- **Per-row overhead dominates simple work.** Profiles of the comparison queries
  show clock reads at 5–13% of runtime, per-row expression setup and name lookup
  in row phases, and per-value reservations. A typed heap scan costs about
  35–40 ns per row; a Midge point read about 350 ns.
- **Optimization is multiplied.** The same improvement (e.g. typed HAVING,
  index-driven reads, filter pushdown) must be implemented once per path, and a
  query's speed depends on which path happens to accept it.
- **Access decisions are local.** `regional_category_sales` scans 12,000 fact
  rows to keep about 375 because the star path cannot choose the
  `(region_id, day_id)` index; the planner that has the statistics is not
  consulted.
- **Correctness surface grows with every path.** Each path carries its own
  fallback rules for staged writes, aliases, NULL vs missing, memory refusal and
  cancellation; the test suite has to cover each copy.

## 3. Target architecture

1. **One physical operator tree per statement**, chosen by the planner. The
   executor runs the tree; it does not re-decide access.
2. **Typed-batch operators** behind one pull interface: scan (heap lanes,
   column store, index range, point reads), filter, project, hash join, hash and
   ordered aggregate, sort/top-k, window, limit, and set operations. Batches
   follow the existing typed batch contract.
3. **The row path becomes an adapter inside the tree, not a parallel executor.**
   A source row that lanes cannot prove is converted by a document-source
   adapter; an expression or type without a native kernel is evaluated by the
   bounded scalar adapter for that expression node only. Final output converts
   typed cells to rows at the wire boundary, as today.
4. **One expression compiler.** `Expr` compiles once per statement to a batch
   program: native kernels for qualified type/operator pairs, scalar-adapter
   nodes otherwise. WHERE, HAVING, JOIN ON, CASE, FILTER and projections all use
   it. Special-case evaluators are deleted as they are covered.
5. **Cost-based access paths** use the existing statistics plus measured storage
   costs (sequential lane row vs point read), with the existing exact fallback
   when statistics are missing or stale.
6. **Batch-granular controls and accounting** (see §4).

## 4. Controls and accounting contract (first slice)

Within the existing contract:

- Cancellation is an atomic load and may stay per lane.
- The deadline is read **once per batch** (at most `DEFAULT_BATCH_SIZE` lanes or
  one storage page) inside operator loops, and **exactly** after every blocking
  wait or test pause: a deadline that passed during a wait is reported at the
  next check, as today.
- Memory is reserved per batch or per operator growth step, never less than the
  bytes actually retained; release order is unchanged.

Clock amortization by call count is explicitly rejected: it broke exact
post-wait detection (`should_preserve_the_embedded_copy_deadline_category_under_storage_pressure`,
`should_expire_active_aggregate_workers_with_complete_cleanup`).

## 5. Preserved invariants

SQL results and error identity (SQLSTATE and message class); statement snapshot
and staged-write overlay visibility; memory admission and release order; the
cancellation/deadline contract above; exact fallback for unproven rows,
historical aliases and NULL vs missing; EXPLAIN and read-path diagnostics; result
caps, LIMIT/EXISTS early stop and portal behavior.

### Two-dimension grouped execution

The #1851 comparison uses an operator over each existing charged hash build.
A probe owns the active upstream batch and resumes at the next match under
the next demand. The grouped kernel and the comparison drain the same pull
loop. Source qualification, dimension filters, finished inputs and snapshot
coverage still come from the star path. The two conditional projections
prepare their column bindings and native or scalar selection once, at the
first joined batch. The physical views are rebound at each batch. The
candidate admits bound integer negation only for a native integer operand.
The kernel uses the scalar width check on the selected CASE branch. Unsupported
unary forms retain the bounded scalar evaluator.

The grouped candidate selects this pull path for two integer equijoins after
the snapshot and shape checks, with no selected fact rows, fact predicate or
residual join predicate. Dimension filters still run before the hash build.
Scalar aggregates, selected-key scans, packed facts and wider joins use their
existing paths. A test-only control selects the callback oracle. Neither path
retries once output has begun. If the optional program directory cannot fit,
the normal per-batch expression projection remains available.

A terminal DISTINCT may suppress repeated probe keys at both edges when the
second edge depends only on the first dimension. With independent fact keys
only the terminal probe may be suppressed. The first probe retains all
matching payloads. Indexed joins keep their separate access rules.

The count of retained joined rows tests whether the consumer kept the final
batch's column directory after folding. It does not measure upstream probe
buffers, independently retained values or whole-request peak memory.

| Obligation | Regression |
| --- | --- |
| Changing demand, duplicates, NULLs and missing matches | `should_resume_each_matching_dimension_lane_given_changing_demand` |
| Cancellation, refusal and release | `should_release_resumed_join_state_given_cancellation_or_refusal` |
| Two dimensions, date bounds, boolean and text filters, signs, fallback | `should_pull_conditional_sums_given_duplicate_dimensions_dates_and_nulls` |
| Staged rows and lazy overflow | `should_preserve_lazy_negation_given_unselected_minimum_and_staged_credit` |
| Pinned read across a commit | `should_keep_pinned_facts_given_a_commit_between_build_and_probe` |
| Checked negation and branch selection | `should_negate_only_selected_integer_case_lanes_at_the_declared_width` |
| ROLLUP, real NULL and window order | `should_keep_null_groups_separate_from_the_windowed_rollup_total` |
| Hidden HAVING inputs | `should_pull_hidden_having_sums_given_two_dimensions` |
| Repeated links and distinct payloads | `should_deduplicate_unindexed_paths_without_losing_distinct_terminal_payloads` |
| Independent probe keys | `should_deduplicate_only_the_terminal_probe_given_independent_fact_keys` |
| Compact report totals | `should_match_the_sales_report_totals_given_preaggregated_fixture_inputs` |
| Original sales report | `should_sum_conditions_over_dimension_joins_without_keeping_the_joined_rows` |

The full sales comparison is `should_pull_the_full_sales_report_given_the_original_memory_limit`.
The candidate implements the grouped dispatch for the two-edge shape behind
the same comparison interface. Before publication, verify the M2 and M3
prerequisites, run the suite with the replaced path disabled and collect the
paired workload measurements.

### Scalar star execution preparation (#1864, #1851)

An original shared physical SELECT plan can keep one immutable scalar star
descriptor for two integer inner equijoins with dimension-only filters. It
holds the projection and join bindings, canonical predicates, aggregate
definitions and output expressions. It applies only at the existing typed
scalar dispatch point after higher-priority shortcuts. Rewritten and nested
plans use ordinary preparation.

The descriptor belongs to the exact plan allocation. Cloning or decoding a
plan starts with an empty memo. Reuse requires a matching live owner, catalog
binding revision, effective database and search path, declared parameter
types and supported expression shapes. Temporary, overlay, user-function
and uncertain contexts keep the existing path. A possible first-relation
index anchor also requires ordinary preparation and selection. The proof
uses the indexed chain's own integer predicate test.

Each execution still checks access and snapshot coverage, admits its own
workspace, binds current parameter values and batch layouts, opens all
sources, applies predicates and rebuilds hashes and aggregate states.
Cancellation and failure remain request-local. A declined descriptor uses
the existing path before reading rows. A started execution never replays.

## 6. Migration strategy

Incremental replacement: each step adds the operator form of a behavior, proves
it against the existing path with differential tests (the existing path is the
oracle), switches dispatch, and then deletes the replaced path. Path count must
go down, never up.

Differential results alone do not prove a deletion safe: a specialized path also
owns fallback and lifecycle behavior (staged-write overlay, historical aliases,
NULL vs missing, memory-refusal retry, cancellation boundaries, EXPLAIN and
read-path diagnostics). Before a path is deleted:

1. its **obligation ledger** lists every such behavior, with the named test that
   exercises it;
2. the complete test suite passes with the old path **disabled** and the new
   operator serving, so any test that silently depended on the old path fails
   first;
3. obligations without a test get a regression before the deletion.

Deletion lands in its own PR after the switch PR, so a regression can be
reverted without reverting the new operator.

| Step | Scope | Replaces | Exit evidence |
| --- | --- | --- | --- |
| M1 | Batch-granular controls in typed operators, scans and row phases | per-row clock reads | existing deadline/cancellation suites; clock reads per row ≤ 1/batch |
| M2 | Operator interface; planner-emitted tree for single-table SELECT and aggregate (scan/filter/project/aggregate/limit) | typed projected read, typed aggregate, column-batch aggregate entry points | differential suite vs row path; fully-typed coverage counter |
| M3 | Expression compiler | per-row filter/HAVING/projection evaluation in covered operators; special cases | differential expression corpus incl. NULL, overflow, collation |
| M4 | Hash join and multi-relation aggregate in the tree | star groups, typed source join, join chain, bounded/selective joins | join differential suite; staged-write and memory-refusal tests |
| M5 | Cost-based scan vs index (range, prefix, point) per relation | local access constants | plan-choice tests from statistics; stale-stats fallback |
| M6 | Sort, top-k, window, set operations | remaining row phases for covered types | existing order/window suites |

Each step is split into reviewable PRs under the repository gate: operator and
differential tests; dispatch switch with the obligation ledger; deletion.

## 7. Measures of success

- Specialized execution entry points (target: one tree executor plus adapters).
- Share of executed statements that run fully typed (new diagnostic counter;
  the test suite and benchmark tiers report it).
- Per-row cost of scan, filter, join and aggregate kernels (tier 1/2 benches).
- The #1864 comparison queries, read as a consequence, not a target.

## 8. Storage dependencies (Midge, owner-scheduled)

Recorded as API gaps, not worked around: a batched point read or sorted-seek
cursor (index-driven reads cost about 350 ns per row through single `get`), and
cheaper frame validation for proven heap pages.

## 9. Review record

Jev (`jev-latest`, 2026-12-13, request and response under
`target/jev/architecture/`), advisory:

| Question | Result | Action |
| --- | --- | --- |
| First step | M1 controls 0.93 (confidence 0.91), M2 0.07 | M1 first |
| Operator interface | pull 1.0 | Pull selected |
| Same-PR deletion leaves a correctness gap | 0.55 | Above 0.30: obligation ledger, disabled-path full-suite probe, separate deletion PR (§6) |
| Per-batch deadline breaks the contract or a test | 0.21 | Below 0.30; exact post-wait checks retained; verified by the full suite in M1 |

## 10. Open decisions

1. Whether the row pipeline remains as a test-only oracle after M6.
2. Parallel execution placement (exchange operator vs today's worker waves).

## Shared scalar aggregates and diagnostic partial groups

[Workload tracking #1864](https://github.com/cntryl/cassie/issues/1864) and
[typed aggregates #1851](https://github.com/cntryl/cassie/issues/1851) share
the following implementation contract.

### Scalar program

Keep the existing scan and join operators. Both can bind aggregate inputs,
update typed states and evaluate a final expression over finished values.
Keep the direct integer lane kernels. A table read may use this program for
a supported integer sum with a zero default, a checked column difference or
a supported conditional difference. Bind at the declared widths and preserve
the scalar evaluation order. Check nullable operands, lazy branches, empty
groups and the output descriptor independently. New argument forms do not
extend the predicate language. Decline unsupported plans before reading rows.
Keep the existing memory, cancellation, timeout and fallback obligations.
When two checked expressions can raise different errors, evaluating a page
at a time can expose a later expression's error before the first expression
has visited every row. Keep ordinary execution when the newly admitted
expressions cannot prove error precedence. Admission includes the owned
temporary values during final projection.

### Diagnostic reuse contract

An explicitly enabled diagnostic instance can test a bounded aggregate
intermediate across statements. Ordinary execution keeps its existing grouped
path. Require a complete unfiltered producer over a proved integer equality
join. Its key contains an attribute of the joined dimension and a separate
fact key. Its state represents exact integer sums and counts. Consumers may
restrict those keys, join the surviving key to a visible dimension and
regroup. Final projections, grouping totals, ordering and windows still
belong to each consumer. A consumer must never infer a calendar, use a
relation absent from its query or depend on the producer's SQL spelling.

Check access on every statement. Prove database family, physical relations,
schema, columns, key roles, multiplicity, full coverage and snapshot-visible
versions of all contributing inputs. An unproved view, a staged change,
a partial scan or an unsupported expression stays on ordinary execution.
Only a complete immutable state may be published. Keep it separate from
unfiltered finished inputs. Charge retained and pinned storage against the
shared limits, admit exposure locally and preserve reclamation. Decline
before use on a failed proof or optional admission. Do not replay after
observable work. No engine changes to Midge, persistent data or public SQL
are required.

The diagnostic holds one entry of at most 256 groups. It requires the
result cache to be off and the input memory pool to be available. Account
for scratch space to reconstruct the partial rows before committing to
replay. Use the original input when a test pause needs every detail row.

To exercise the private diagnostic on the seed-42 sales fixture, run the
following from a checkout with no other bench settings.

```sh
CASSIE_STORAGE_MODE=memory BENCH_APPLICATION_PARTIALS=1 \
  BENCH_APPLICATION_WARMUPS=5 BENCH_APPLICATION_SAMPLES=100 \
  cargo bench --locked -p cassie-e2e --features replay-benchmark-observation \
  --bench tier3_application_queries
```

Both instances execute the same unfiltered producer. Only the enabled
instance can retain its states. The benchmark checks the original regional
rollup and monthly trend against their fixture answers. It measures the
producer separately, reports first and repeated reads and checks memory
release after eviction and shutdown.

Measure construction separately from reuse. Check two consumers with different
predicates, corrections to each source, a pinned view across a commit, memory
pressure and ordinary execution with the diagnostic off. Unchanged Docker
parity remains the release comparison. Diagnostic measurements alone cannot
justify enabling cross-statement reuse by default.
