# Benchmark navigation

The [performance contracts](performance-contracts.md) own benchmark scope and
acceptance rules. The [local replay driver](../benches/tier3_replay_durability.md)
records write/clean-reopen diagnostics; the separately selected
[projection replay profiles](projection-replay-profiles.md) define the finite
read campaign, source-copy ownership, execution-path attestation and operator
interpretation. Diagnostic profiles and counters are not durability receipts.

To localize a slow projector write, run `python3 tools/projection_write_diagnose.py`.
It reports the five pgwire exchanges and native commit counts from the same
transaction. [Short diagnostic and measured baseline](projection-write-diagnosis.md)

## Running registered benchmarks

Each owner is a plain Cargo bench target, run the same way locally and in
Actions. `STRESS_PROFILE` selects `smoke`, `default` or `release` samples and
`STRESS_OUTPUT_DIR` the `cntryl-stress` output directory. Product owners also
read `CASSIE_BENCH_PRODUCT_PROFILE` (`smoke` or `full`) and
`CASSIE_BENCH_PRODUCT_OUTPUT_DIR`. Use a Linux arm64 host for comparable
native-disk evidence. `tier5_scaling_graph` always runs on its registered
`local-dev-graph-topology-memory-64m` deployment profile; other owners use
`CASSIE_BENCH_DEPLOYMENT_PROFILE_ID`.

```sh
# List registered timed owners in a tier.
cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- registry \
  | jq -r '.[] | select(.category == "timed" and .tier == 3) | .target'

# Run one owner in its release profile, writing cntryl-stress output below target/stress.
STRESS_PROFILE=release STRESS_OUTPUT_DIR="$PWD/target/stress" \
  cargo bench --locked --workspace --bench tier3_system_query

# Run a deterministic, diagnostic smoke profile.
STRESS_PROFILE=smoke cargo bench --locked --workspace --bench tier3_system_query

# Verify the timed owner inventory against the complete-suite manifest.
cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- check
```

The [mixed time-series workload](time-series-mixed-workload-qualification.md)
keeps its own qualification commands, oracle, and artifacts. The generic timed
launcher and complete-suite manifest use the same owner inventory.

The engine's `perf.sql.parameter_type_admission.128` scenario measures type
admission during binding, while the historical `perf.sql.parameter_binding.128`
measured wire value decoding, now covered by `bind_parameter_decode` in the
server's `tier2_subsystem_protocol_handlers` benchmark.

The [database schema setup diagnostic](../tools/database_schema_setup.py)
uses Docker and `psql` to time CREATE DATABASE and schema setup through pgwire.
The schema contains 160 tables, four indexes, and three property graphs. Each
case gets a disposable memory-mode server. Empty churn and populated churn
verify every DROP, while the retained case leaves populated peers live for
comparison. The parallel cases run four and nine independent clients with
authentication admission sized for the workload. The diagnostic retries DROP
for up to 20 seconds when Cassie reports `55P03` during deferred schema cleanup.
The JSON lines include per-database timings, initial DROP refusals, retry
counts, and final errors. A failed case returns a nonzero exit status.

```sh
python3 tools/database_schema_setup.py --image "$CASSIE_IMAGE"
```

The timed workflows use `ubuntu-24.04-arm` and the Rust 1.100.0 toolchain pinned in
`rust-toolchain.toml`. Bench Smoke (`bench-smoke.yml`) runs only when it is
started manually. It checks the shared registry once, then compiles three groups
one after the other on ARM64 and runs each group's registered timed and product
benchmarks at the smoke profile. `cassie-e2e` and `cassie-engine` each have a
job. A third job covers the rest of the workspace, including new crates and
default library and binary harnesses. Artifact names include the group, run and
attempt. On pull requests, the Clippy step of `ci.yml` checks that every
benchmark target compiles.

| Workflow | Profiles | Trigger |
| --- | --- | --- |
| **Bench Smoke** (`bench-smoke.yml`) | `smoke` | Manual |
| **Bench Tiers 1–3** (`bench-tiers.yml`) | `smoke`, `standard`, `full` | Manual or daily |
| **Bench Integration** (`bench-integration.yml`) | `smoke`, `standard`, `full` | Manual or weekly |
| **Bench Endurance** (`bench-endurance.yml`) | `smoke`, `standard`, `full` | Manual or weekly |
| **Bench Soak** (`bench-soak.yml`) | `smoke`, `full` | Manual or monthly |
| **Bench Product** (`bench-product.yml`) | `smoke`, `full` | Manual from `main` |

The four timed workflows call the shared `bench-run.yml` runner, which checks the
registry, selects the owners for the requested tiers, and runs one owner per job.

Scheduled Tiers 1–3, Integration, and Endurance runs use `standard`. Scheduled Soak uses
`full`. Manual Tier dispatches can select one
tier or all three. Integration runs end-to-end transport and system scenarios.
Endurance runs larger sustained-pressure workloads. Soak runs mixed, transport,
and indexed-recovery workloads for one hour of measurement in `full`, within
a six-hour job limit. Smoke results are diagnostic. Each timed owner gets its
own job and report. Manual Bench Smoke runs each timed and product owner
once at the smoke profile.

The workflows use the registered Cargo target names. The internal registry
tiers 4, 5, and 6 map to Integration, Endurance, and Soak, respectively.

Set `owner` in a manual **Bench Tiers 1–3** or **Bench Integration** dispatch
to run just one registered timed Cargo target in the selected tiers. For
example, select `tier3` with `tier3_system_typed_primitive`, or use
`tier4_integration_pgwire` in Bench Integration. Leave `owner` blank to run
every timed target in the selected tiers. An unknown target or a target
outside the selected timed tiers fails the registry job.

The registry classifies `relevance_cranfield`, `tier3_application_queries`,
`tier3_replay_durability` and `tier4_pgwire_fixture_profile` as diagnostics.
The smoke workflow compiles those targets and the measurement workflows
leave them for direct Cargo runs.

The product workflow is manually dispatched from `main`. The existing product
owners run on Linux ARM64, with non-vector owners running serially. A `vector`
dispatch selects one of
`exact`, `hnsw-1`, `hnsw-2`, `ivfflat-1`, or `ivfflat-2` and one half-open
query-ID range such as `0..250`; repeat the dispatch for other ranges and
configurations. Full vector runs require the private
`CASSIE_BENCH_VECTOR_INPUT_URL` HTTPS archive and verify pinned input hashes in
the benchmark owner. Corpus inputs and the downloaded archive are never
uploaded as workflow artifacts; only product results are retained. Missing
private input blocks the archive-backed full vector mode.

Choose `metric=vector-generated` to generate and compare one corpus on a standard
Linux x86-64 runner using the pinned Python 3.12 recipe. Select `generated_model`
(`bge-base` or `bge-small`), `generated_set` (`10k` or `100k`), and
`generated_distance` (`cosine` or `l2`). The same generated files feed exact
search and both settings of HNSW and IVFFlat across the registered filters. A
`smoke` run measures the first 25 queries per committed split. A `full` run uses
each complete 1,000-query split for the selected corpus and metric. The
archive-mode configuration and range inputs apply only to the archive runner.
The artifact holds per-query measurement JSON, file checksums and runner
metadata. Generation stays opt-in and uses public sources. The full matrix, 0.90
recall@20 floor and paired p95 improvement beyond measured noise remain
qualification requirements.
[Embedding recipe](../tools/embeddings/README.md) · [Vector qualification](vector-metric-qualification.md)

### Frequent-term ranked search

The Tier 3 `search_ranked_half_corpus` workload covers [#2046](https://github.com/cntryl/cassie/issues/2046).
Its independent 100k memory fixture contains 32 analyzed tokens per document,
and exactly half the documents contain the query term. The ranked query uses
`LIMIT 10`. An independent BM25 formula and known
document IDs check the tied results. The existing ranked snippet and scoring
expression workloads keep their own fixture and oracle.

```sh
STRESS_PROFILE=smoke STRESS_FILTER=search_ranked_half_corpus \
  cargo bench --locked -p cassie-e2e --bench tier3_system_query
```

The fixture disables the result cache, uses the same 128 MiB query budget as
the other Tier 3 search cases and keeps load and indexing out of query time.
The receipt reports the known input match count separately from observed
statement candidates and peak accounted query memory. It requires posting
activity without row-scan fallback before timing. The fixed-budget search regression separately checks a small and a large
number of matching documents.

## Compare a kernel with its subsystem

Run a single crate's Tier 1 and Tier 2 owners, then choose a relevant embedded
case from [the Tier 3 catalog](../crates/cassie-bench-support/src/performance_benchmark_catalog_tier3.rs).
For example, these commands check SQL identifier and literal handling, parsing,
and a query that joins two tables.

```sh
STRESS_PROFILE=smoke cargo bench --locked -p cassie-sql --bench 'tier[12]_*'
STRESS_PROFILE=smoke cargo bench --locked -p cassie-e2e --bench tier3_system_query -- --workload vectorized_join_query
```

Read the `operation_unit` and `fixture_rows` metadata together. One core
batch includes admission and release of all 128 leases. One catalog batch
creates a detached snapshot and looks up all 128 databases. Runtime reports
each row materialized into a tracked query result. Both core and runtime
record the measured tracker's peak in bytes after timing. DDL reports each drop
plan, including the owned copy of the 128 declarations it consumes.

The following workloads replace older measurements. Capture a fresh
baseline for each replacement. The [Tier 1](../crates/cassie-bench-support/src/performance_benchmark_catalog_tier1.rs)
and [Tier 2](../crates/cassie-bench-support/src/performance_benchmark_catalog_tier2.rs)
catalogs list the corresponding scenario IDs.

| Crate | Retired workload | Current workload |
| --- | --- | --- |
| Core | `request_memory_reserve_release_batch` | `shared_lease_batch` |
| Runtime | `error_classification`, `error_classification_batch` | `classify_prebuilt_error`, `materialize_result_rows` |
| SQL | `identifier_reference_key` | `prebuilt_identifier_key` |
| Catalog | `catalog_database_map_batch` | `snapshot_database_lookups` |
| DDL | `composite_primary_key_name`, `constraint_drop_plan` | `assign_prebuilt_key_name`, `owned_constraint_drop_plan` |
| Expressions | `like_match`, `like_match_batch` | `like_prebuilt_escape`, `numeric_template_eval` |
| Planner | `cte_dependency_mask_batch` | `optimize_inner_joins` |
| Binder | `expression_parse_rebind`, `statement_parse_rebind` | `common_case_type`, `resolve_aliased_columns` |
| Maintenance | `retention_due_window`, `retention_due_batch` | `retention_schedule_states`, `retention_window_plan` |
| Mutations | `insert_conflict_decision`, `insert_payload_batch` | `insert_conflict_targets`, `insert_payload_rows` |
| Storage | `key_encode_decode`, `indexed_lookup`, `committed_write_batch` | `prebuilt_id_key_round_trip`, `prepared_index_lookup`, `prepared_write_batch` |
| Executor | `validity_bitmap_build`, `integer_lane_visit` | `pack_validity_bitmap`, `selected_integer_sum` |

The additional SQL kernel `dollar_quoted_content` isolates matching delimiters.
The planner takes one parsed three-relation join and hydrated statistics as
input. It counts each reordering as one plan. The binder resolves 128
qualified references against two namespaces. For separate binding, logical
planning and physical planning measurements, run the engine's
`tier2_subsystem_sql_planning` target.

For mutations, discard the old `insert_payload_batch` row rates. The owner
counted the 128 fields of a single payload as 128 rows. Each invocation of
`insert_payload_rows` builds 128 independent three-field payloads and counts
only completed rows. A sample with 32 invocations therefore covers 4,096 rows.

The storage lookup visits all 1,024 prepared keys and counts each lookup.
The write workload counts one buffered transaction that overwrites 1,024
prepared entries. Both use Midge in memory mode.

For the executor, one Tier 1 operation packs 2,048 validity flags. One
Tier 2 batch sums 85 non-null integers from 128 selected lanes of a 256-lane
input. The engine's `tier2_subsystem_executor` separately measures filters,
projections and top-k selection.

The search and vector owners preflight known results before timing tokenization,
BM25, posting merges, distances and candidate or probe selection. For full
retrieval, `tier3_system_query` uses a supplied vector. To measure generation,
run `tier1_hotpath_local_embedding` and `tier2_subsystem_local_embeddings`
in `cassie-embeddings`.

For system measurements, follow the [Tier 3 accounting rules](performance-contracts.md#tier-3-query-accounting)
before comparing historical results.

## Find application query hotspots

Run the embedded diagnostic from the repository root with the Rust
toolchain. It checks the SHA-256 of the committed seed 42, scale 1
fixture before creating a database, then verifies answers against the
exact same inputs and SQL used in the 14-query comparison. See the
[fixture regeneration command](../tools/parity/README.md) and the
[Tier 3 application baseline](evidence/tier3-application-2026-12-20/README.md).

```sh
BENCH_APPLICATION_FILTER=regional_quarter_rollup BENCH_APPLICATION_QUERY_MIB=256 BENCH_APPLICATION_WARMUPS=2 BENCH_APPLICATION_SAMPLES=5 CASSIE_STORAGE_MODE=memory cargo bench --locked -p cassie-e2e --bench tier3_application_queries
```

Use `BENCH_APPLICATION_FILTER=sales` for the quarterly rollup, monthly trend,
category sales and the fact scan control together. A filter matches a
case-sensitive substring of `workload/query`. Omit it to run all 14 requests
across Sales, RBAC and Accounting. An empty or unmatched filter fails. Only
selected workloads load tables. Each uses a fresh database with the original
keys and indexes. Storage defaults to memory. Set `CASSIE_STORAGE_MODE=local`
for an isolated temporary disk database. Defaults are 256 MiB of query
memory, three warmups and 20 measured repetitions.

The benchmark writes JSON lines for the profile, setup and each verified
query. `first_ns` measures the first execution of that SQL after setup.
The warm `samples_ns`, median `p50_ns` and nearest-rank `p95_ns` exclude
that first execution and warmups. Each timer covers embedded SQL execution
through materialized result delivery. Every request checks the complete
ordered answer outside the timer, including empty result sets. A fixture
error, result mismatch or SQL result-cache hit fails the run.

Compare `first_work` and `repeat_work` for the first request and final warm
sample. `sample_work` follows the order of `samples_ns`. The benchmark
captures access, plan-cache, join and storage counters immediately around
each statement, outside the timer. A join strategy requires a positive
execution delta and reports the last strategy within that statement.
Memory comes from that request's tracker. `storage_data.reads` is the
runtime's data-read counter. One read count does not describe the entries
a scan visits or physical I/O. SQL result caching is disabled.

Use the same filter, storage mode, budget and sample counts before and
after a change. Repeat the unchanged binary first to estimate local
variation. Check exact answers, physical work and the scan control before
starting longer comparisons. The separate matched PostgreSQL wire runs
determine client latency and parity.

Set `BENCH_APPLICATION_CLIENT=pgwire` to also time every statement over a
loopback pgwire connection, using the simple protocol. The server shares the
process and the database, and binds its listener before it starts. Each
measured repetition runs the embedded request, then the same SQL over the
wire. The wire answer is checked as text against the same expected rows,
with integers compared as numbers. A query line keeps the embedded fields
and adds a `pgwire` object with `first_ns`, `samples_ns`, `p50_ns`,
`p95_ns` and `overhead_p50_ns`. That last field is the difference between
the two interleaved medians, clamped at zero. It includes differences
between the embedded and loopback paths. All work counters in the
query event describe the embedded statement.

The work counters also cover access that is not a row scan: aggregate
acceleration, column batches, covering indexes, time-series buckets,
parallel scans and aggregation, rollup rewrites and the bounded, top-k and
keyset read paths. A query that reads storage with no counted access path
uses a path the runtime does not count yet. `fallback_reasons` names the
runtime's last fallback reason for parallel aggregation, column batches,
time series, rollups and joins, only when that fallback counter moved during
the statement.

### Work observed on first and repeated statements

Run the embedded observation mode on the same pinned fixture and ordered
answers. Omit the filter to observe all 14 queries. The mode checks the
first request, runs the configured warmups without a trace collector, checks
one repeat and then obtains the plan with plain `EXPLAIN`. The two observations
share a database. A repeat follows the first request even with zero warmups.

```sh
BENCH_APPLICATION_OBSERVE=1 BENCH_APPLICATION_FILTER=users_with_permission \
CASSIE_STORAGE_MODE=memory cargo bench --locked -p cassie-e2e --bench tier3_application_queries
```

The `observation_profile` JSON line identifies the fixture, settings and
selection. Each `query_observation` line reports `first_execution` and
`execution` for the repeat. Each includes the verified row count, request
memory after result drop, runtime counter deltas, statement work counts and
the adapter's instrumented scan entries. Statement data-read counts track
operations charged to the request. Instrumented scan entries count visits
reported by participating native cursors. These counts have different
units and neither counts physical disk I/O.

The typed profile captures transport batches and scalar or grouped
aggregate completions emitted on the calling thread during the observed
request. An empty event list cannot rule out typed execution or decoding.
An event only describes its own batch or operator. The plan comes from a
separate plain `EXPLAIN` request and is serialized in `planned` by the
embedded API.

Each `typed_plan_work` event records `phase`, `outcome`, `elapsed_ns`, `count`
and `retained_bytes` for one invocation. `binding` records the top-level lookup,
`expression` records scalar projection binding, and `dispatch` identifies the
selected route. `index` reports the scalar registry check. `anchor` distinguishes
index checks from structural exclusions for star joins.
`prepare` and `execute` report their outcomes separately. `memo` reports
admission separately from retained descriptor bytes on installation or a hit. Compare the
first and repeat traces separately. A plan-cache hit alone gives no evidence
of descriptor reuse. Check `omitted_events` before interpreting totals.
Nested phase timings may overlap.

`typed_join_probe_keys` counts keys reached by one completed hash probe call.
`direct_integer_heads` counts reads from stored integer lanes or one gather
over them. `cell_heads` counts reads through the general cell accessor.
Both include NULL and unmatched keys, even if the call produced no rows.
A resumed duplicate chain adds no count for its already probed key. Zero
demand, an exhausted input and failed calls emit no new probe event.

Observation mode emits no latency samples and rejects combinations with
`BENCH_APPLICATION_CLIENT=pgwire` or `BENCH_APPLICATION_PROFILE`.
The receipt is part of the work tracked in [#1869](https://github.com/cntryl/cassie/issues/1869).

### Where the time goes

Set `BENCH_APPLICATION_PROFILE` to an absolute directory to profile each
selected query after its timed samples. Build with line tables, so that
inlined frames resolve to the module of their source file:

```sh
CARGO_PROFILE_BENCH_DEBUG=line-tables-only CASSIE_STORAGE_MODE=memory \
BENCH_APPLICATION_CLIENT=pgwire BENCH_APPLICATION_FILTER=profit_and_loss \
BENCH_APPLICATION_PROFILE=$PWD/target/bench-profiles \
cargo bench --locked -p cassie-e2e --bench tier3_application_queries
```

For each query and client, a separate loop repeats the request for at
least `BENCH_APPLICATION_PROFILE_MS` (default 2000) while every thread of
the process is sampled at `BENCH_APPLICATION_PROFILE_HZ` (default 997) of
CPU time. The pgwire loop covers the client, the server's protocol handling
and the engine in one profile. Timed samples never run under the profiler,
and the profiled loop does not check answers, which the timed samples
already did.

Each loop writes a `cpu_profile` JSON line, plus `<workload>.<query>.<client>.folded`
stacks and an `.svg` flame graph in the directory. Every sampled stack is
charged twice, each time to the innermost frame that matches a rule:

- `phases` is the lifecycle step: `parse`, `bind`, `plan`, `execute`,
  `session` (the engine's statement handling around them), `pgwire_protocol`,
  `pgwire_client`, `async_io` or `harness` (the loop itself, including
  dropping each result).
- each phase's `components` is the kind of work inside it: `storage`,
  `row_decode`, `scan_cursor`, `values`, `name_resolution`,
  `function_registry`, `memory_accounting`, `interrupt_checks`, `feedback`,
  `metrics`, `schema_cleanup`, `executor`, `planner`, `binder`, `sql_parser`
  and so on. The session's scan cursor is phase `execute`; runtime helpers
  take the phase of their caller.
  A column-name lookup made during execution is phase `execute`, component
  `name_resolution`.

`cassie_functions` ranks the innermost Cassie function of each sample,
including the library code it called, and `leaf_symbols` the innermost
symbol. `allocation` and `memory_copy` count samples whose innermost symbol
is the allocator or a memory copy, across all phases. Every share comes with
`cpu_ns_per_request`, its share of the measured process CPU time per
request. `cpu_per_wall` below 1 means the request waited rather than
worked. `sample_coverage` compares sampled with measured CPU time; well
below 1 means the profiler lost samples. The rules are in
[`classify.rs`](../crates/cassie-e2e/benches/tier3_application_queries/classify.rs).

## Mechanism costs behind the comparison queries

Two timed owners measure, one at a time, the mechanisms that the comparison
queries spend their time in. Each reports a cost per unit, so a change to one
mechanism can be compared before and after. Each checks its answer once,
outside the timer.

- `heap_lane_scan` in `tier2_subsystem_storage` reads a whole 2,048-row heap
  table through `MidgeRowCursor::try_next_lanes`: the Midge cursor, the
  per-row key check and the row-blob lane decode. The cases vary one factor
  at a time:
  - the stored width, 8 or 32 fields;
  - how many fields are selected;
  - their type: bigint, text or date;
  - NULL density: one row in ten is NULL.

  The unit is a row. The difference between cases is the cost of each
  selected field.
- `tier2_subsystem_operator_shapes` runs complete statements through
  `Cassie::execute_sql` on 512-row and 2,048-row tables (the Tier 2 fixture limit). The data and SQL
  are chosen so one mechanism does the row work:
  - `scan_filter_aggregate`: a typed scan, an integer filter and an aggregate;
  - `case_aggregate`: `CASE` with text `IN` and `=`, plus integer arithmetic;
  - `date_filter_aggregate`: a DATE lane compared with a literal;
  - `hash_join_group`: a dimension hash join and `GROUP BY`;
  - `index_join_distinct`: an indexed join chain, then `DISTINCT` and
    `ORDER BY`;
  - `json_extract_1_field` and `json_extract_10_fields`: one and ten text
    fields from the 4 KB JSONB document of each row;
  - `index_rows`: an index range, then the row of every entry;
  - `point_lookup`: one primary-key row.

  The row shapes count rows of work per statement, so the cost per row
  appears at both scales. A cost that falls as the scale grows is a fixed
  cost per statement. `point_lookup` counts statements.

```sh
cargo bench --locked -p cassie-storage --bench tier2_subsystem_storage -- heap_lane_scan
cargo bench --locked -p cassie-engine --bench tier2_subsystem_operator_shapes
```

## Compare with PostgreSQL in Docker

In-process numbers find costs; they do not decide parity.
[PostgreSQL parity](../tools/parity/README.md) is one command. It runs
Docker-hosted Cassie, built from the commit under test, against Docker-hosted
PostgreSQL 19.0 with the same limits. It checks the SQL corpus and the 14
workload queries, then times those queries with 2 vCPU and 4 GiB per server,
each as simple text and as a prepared statement. The ship bar is a passing full
run in both protocols.
It also times ordinary writes and reports the ratio to PostgreSQL with
`synchronous_commit` off and on. The write cases do not decide parity.

```sh
python -m tools.parity
python -m tools.parity --writes-only
```

The [PostgreSQL 19.0 baseline](evidence/postgresql-19-baseline-2026-12-19/README.md)
records the 14-query matrix and performance goal for PR #1952. It includes
raw measurements and exact reproduction steps.
