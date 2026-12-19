# Benchmark coverage by crate

## Scope of the restart

[PR #1952](https://github.com/cntryl/cassie/pull/1952) starts this review at
`46ba6fa4`. The original benchmark checkpoint is `3d764419`. Work stops after
each crate for review. A benchmark registration by itself establishes no
optimization result. See [how to run the benchmarks](benchmarks.md) and the
[measurement contract](performance-contracts.md#typed-runners-and-timing).

| Order | Crate | Review state |
| --- | --- | --- |
| 1 | cassie-core | Measured and awaiting review |
| 2–5 | cassie-runtime, cassie-sql, cassie-vector, cassie-catalog | Pending |
| 6–10 | cassie-ddl, cassie-embeddings, cassie-expressions, cassie-planner, cassie-search | Pending |
| 11–15 | cassie-binder, cassie-maintenance, cassie-mutations, cassie-storage, cassie-executor | Pending |

## Core audit

This inventory contains 136 Tier 1 cases (134 new), 34 Tier 2 cases
(33 new) and three embedded cases (two new). Measured means the workload
and its preflight ran under the default profile on both baseline trees.
Qualification also requires a decision on the affected performance paths.

The production roots in [lib.rs](../crates/cassie-core/src/lib.rs) are
`request`, `types` and `catalog`. At both checkpoints the crate measured
`request_memory_reserve_release` (one local 128-byte lease at a time),
`request_cancellation_check` (active handle without deadline) and
`shared_lease_batch/128` (128 concurrent 256-byte leases). The last case
checks refusal during setup but only times success. The earlier standalone
absorb probe had no registered artifact. Engine `value_comparison` calls
`filter::evaluate_expr_value`, so its rate includes expression dispatch.
Runtime `materialize_result_rows` includes result construction. Neither isolates
core's value ordering or recursive heap estimates.

The only production delta in core from A to B is in
[request.rs](../crates/cassie-core/src/request.rs). It publishes admitted bytes
during successful recursion unwind, makes reserve and drop wrappers eligible for
inlining and skips release for empty leases. `AccountedVec::try_new`, controlled
names, full-text retrieval and HNSW traversal all start with empty leases.
Storage cardinality statistics also start siblings at zero. A lease must retain
its tracker, even at the limit, and support subsequent growth, shrink, transfer
and classified refusal without leaving a partial charge.

### Reading the matrix

Paths in the first column are relative to `crates/cassie-core/src`.
Downstream paths name the crate and source module. Workloads live in
`tier1_hotpath_request_controls` and `tier2_subsystem_core`. The original
target names stay stable. Use the `request_` prefix for Tier 1 controls and
`core_` for both tiers of value workloads. Braces list alternative suffixes.
A Tier 1 operation includes producing and consuming one result or expected
error. Tier 2 counts a completed collection, including any production
allocations and drops. Scales below are inputs per collection.

Tier 3 uses 100,000 generated integers. **Limit** is the existing
`perf.executor.generated_source_limit.100k` control, selecting the first 16
even values with result caching disabled. **Projection** and **Extrema**
denote the embedded resource and text workloads described below.
A dash refers to the exclusion in the final column. An associated workload
shows the surrounding system behavior only where the caller reaches that
kernel. Other tier owners are listed for context and are outside the core
optimization comparison.

### Request lifecycle and retained memory

| Behavior and owner | Callers | Tier 1 | Tier 2 | Tier 3 | Variations and independent oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Cancellation and deadline precedence, `request::Interruption` | runtime/controls/execution, engine/app/query_lifecycle | cancellation_check, deadline_{active,expired}, explicit_cancelled, rest_retired | cancellation_lifecycle | Limit, Projection | Active, expired, explicit cancel and retired REST deadline return the expected distinct outcomes | Measured | No timed SQL race. Async notification and socket cancellation belong to Tier 4 |
| Admission, atomic counters and release, `request::RequestMemory` | runtime/controls_state, storage/adapter/fulltext_retrieval/controlled | memory_reserve_release, zero_lease, shared_{zero_lease,lease} | shared_lease_batch, nested_lease_lifecycle | Projection | Zero, exact fit, two and three levels. Check every live total, peak and final zero | Measured | Concurrent pool saturation belongs to Tier 5 |
| Grow, shrink, absorb and sibling transfer, `RequestMemoryReservation` | storage/adapter/cardinality_stats, expressions/values/semantic_index | zero_lease, shared_zero_lease | local_absorb, shared_absorb, nested_lease_lifecycle | Projection | 4, 128, 1024 steps. Reject one extra byte, recover and reuse capacity. Transfer without duplicate charge | Measured | No public SQL operation transfers a particular sibling |
| Refusal classification and observation, `reserve_tracker_memory` | executor/batch/operator_memory, runtime/request/partial_explain | {local,shared,overflow,observed}_refusal | nested_lease_lifecycle, denied_values | Projection preflight | Exact requested and limit bytes, refusal revision, no failed peak publication | Measured | Arithmetic overflow requires a synthetic tracker state |
| Reclaim, retry and shared-payload views, `try_reserve_tracker_memory`, `reserve_shared_exposure` | engine/runtime/execution_result_cache | shared_exposure | cache_reclaim, exposure_fallback | — | Same pool charges the local view only, unrelated pool needs ordinary admission, release on pressure and retry | Measured | SQL cache disabled. Pool identity and reclaim callbacks are explicit subsystem inputs |
| Owned slots, recursive clone size and builder admission, `request/accounted`, `retained` | engine/executor/execution/modifying_ctes, source_join/accounting | retained_{inline,array,schema}, lookup_bytes | accounted_values, denied_values | Projection | Slot sizes plus owned capacity, nested elements, 4/128/1024 values and one byte short. Compare exact retained prefix | Measured | No independent SQL switch for lookup-table overhead |
| JSON heap and serialization accounting, `accounted/json`, `retained` | engine/executor/filter/evaluation, storage/adapter/streaming_scans | retained_{json,decoded,payload}, serialized_json | — | — | Compare map occupancy policy, decoded vs owned empty maps and serializer length against explicit sizes | Measured | Distinct estimates apply to different owners. Document conversion and persistence compose them outside core |
| Admitted directory resizing, `accounted/allocation` | engine/executor/execution/graph_table/lazy | — | admitted_directory | — | 4/128/1024 slots, old and new backing stores coexist at growth. Check contents, peak and release | Measured | Resizing requires a growing collection. SQL cannot select allocation steps |
| Controlled copying, `request/text` | engine/app/vector_search/result_cache, catalog/controlled_name | copy_{short,unicode,cancelled} | copy_text_rows | — | Short, chunked UTF-8 and interruption. Compare bytes and overlapping reservations | Measured | Catalog and cache consumers select copying internally |

### Values, codecs and semantic order

The `types/extended` subtree below is abbreviated to `extended`.
The typed rows, semantic groups, extrema and catalog collections use 8, 128
and 1,024 inputs. An isolated converter with no separate collection or system
path is marked accordingly.

| Behavior and owner | Callers | Tier 1 | Tier 2 | Tier 3 | Variations and independent oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Width, syntax and checked integer arithmetic, `types/integer` | engine/executor/filter/integers | integer_{decimal,radix,range,invalid,mul,div_zero} | — | — | Decimal, underscored radix minimum, overflow, malformed separators, exact product and divide-by-zero variant | Measured | Expression binding and evaluation own statement composition |
| Boolean, BYTEA, character and UUID conversion, `types/{boolean,bytea_input,char_text,name,uuid_text}` | engine/app/bulk_ingest, expressions/values/array, server/pgwire | boolean, bytea_{hex,escape,invalid}, name_utf8, char_padding, uuid{,_invalid} | — | — | Mixed case, large hex, octal escapes, odd nibbles, UTF-8 byte boundary and pad counts, literal UUID bits | Measured | Protocol decode and COPY add framing and storage. No independent embedded transport |
| Float parsing, shortest spelling and numeric extraction, `types/{value,numeric,float_input,float_text}`, `extended/real` | runtime/accounted/json_arena, server/pgwire/connection/codecs | float_{parse,overflow,nan,format,subnormal}, real_parse, int_to_float, float_to_int | semantic_groups | — | IEEE bits at 2^53, overflow, NaN and least positive subnormal spelling | Measured | The real carrier is composed in typed_rows. No separate SQL path for the stack formatter |
| Decimal input, scale, key, conversion and binary I/O, `extended/{numeric,numeric_decimal}`, `types/typed` | server/pgwire/connection/codecs, expressions/values | decimal_{parse,wide,exponent,typmod,overflow,compare,key,format,send,receive,invalid_binary,to_float}, float_to_decimal | typed_rows | — | Large coefficients, scale changes, overflow and malformed wire input. Check literal decimal text, ordering and bytes | Measured | Binary receive is a protocol boundary |
| Arbitrary precision math, `extended/{numeric_math,numeric_power}` | expressions/math, executor/aggregate/statistical | decimal_{add,align,multiply,divide,div_zero,power,sqrt} | — | — | Equal and unequal scales, known products, quotients, powers and roots, invalid division | Measured | Function selection and statistical aggregation belong to expressions and executor |
| Index carriers and precision checks, `extended/index_key` | engine/executor/execution/index_probe_canonicalization, storage/adapter/scalar_indexes | numeric_index, numeric_probe_{exact,lossy}, real_{index,probe} | — | — | Numeric losslessness boundary and stored f32 versus probe f64 | Measured | Index maintenance and probe selection run in storage and engine |
| Calendar, lexer, session and zone resolution, `extended/temporal/{decode,time_input,tokens,calendar,zone,tzif}` | expressions/values/controlled_temporal, engine/app/session_settings | date_{leap,invalid}, time_precision, timestamp_{local,offset,named}, zone_{lookup,transition} | typed_rows | — | Leap boundary, invalid date, fractional precision, offset versus named zone and transition instants | Measured | Timing zone database installation or process cold start would mix deployment with conversion |
| Legacy timestamps, formats, intervals and binning, `types/temporal`, `extended/temporal/{encode,format,interval,interval_input,functions,ops}` | engine/executor/filter/temporal*, server/pgwire | timestamp_{canonical,legacy,template,render}, interval_{parse,add}, date_bin | timestamp_min_max | — | Exact strings, interval components, bucket boundaries, mixed precision and expected extrema | Measured | Time-series scans exercise window selection, without proving template formatting |
| Network, bit and LSN operators, `extended/{network,network_ops,bit_string,bit_ops,pg_lsn}` | engine/executor/filter, engine/sql/binder/extended_inference | inet_{ipv4,ipv6,contains}, cidr_invalid, macaddr, lsn, bit_{hex,position,concat} | typed_rows | — | IPv4/6, invalid host bits, containment, byte strings, bit offsets and concatenation | Measured | Type-dispatch kernels. SQL function catalogs and casts are other owners |
| JSON and JSONB, `types/{json,jsonb_format,jsonb_key}` | server/pgwire/connection/result_frames, expressions/values | json_clone, jsonb_{validate,invalid,format,sparse,compare} | — | — | Nested copy, validation failure, key ordering and numeric equivalence | Measured | SQL path, mutation and containment operate in expressions |
| Arrays, records and vectors, `types/{array_value,array_bounds,composite,vector}` | engine/executor/filter/{array_operators,composite_cast}, server/pgwire, executor/ordering | array_{nested,ragged,text,storage,key,compare}, record_{key,text,binary}, vector_key | engine graph binding and expansion | graph hierarchy | Rectangular vs ragged, NULLs, dimensions, canonical text and storage, record wire image, vector bits | Measured | Graph binding and path construction exercise composite carriers only. Distance kernels live in vector |
| Semantic equality, hashing and ordering, `types/semantic` | storage/adapter/column_batches/summary, engine/executor/execution/aggregate_exec/state | semantic_{integer,mixed,hash,text,long,legacy} | semantic_groups, text_min_max, timestamp_min_max | Extrema | Numeric equivalence, skew, NULLs, common prefixes and legacy UTC widening. Check histogram and independent minima/maxima | Measured | SQL ordering may use typed lanes, so only the traced aggregate is attributed |
| Retained normalized key estimates, `types/semantic::SemanticValue::estimated_bytes` | expressions/values/semantic, engine/executor/execution/{window_exec/keys,aggregate_exec/state} | — | — | — | Arrays, typed records and controlled JSONB keys | Excluded | Core returns zero for the generic expression payload variants. Measure the actual typed keys and their byte admission in the expressions milestone with window and aggregate callers |
| Lane validity and materialization, `types/lanes` | storage/adapter/lane_cache, executor typed columns | lane_{value,null,utf8} | — | — | Word boundary, flags, NULL placeholders and UTF-8 slicing | Measured | Typed executor operators can consume carriers without calling `value_at` |

### Identity and catalog paths

| Behavior and owner | Callers | Tier 1 | Tier 2 | Tier 3 | Variations and independent oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Canonicalization, suffix matching and controlled parsing, `catalog/{scope,identifier,controlled_name}` | catalog/catalog/metadata/snapshot, engine/catalog/rest_catalog, engine/sql/binder/context | scope_{plain,quoted,miss,canonical,controlled}, path_{escape,invalid} | catalog_resolution | — | Unquoted folding, quoted case and escapes, misses and invalid paths. Verify exact match set | Measured | Cached plans bypass lookup. REST cancellation has no embedded SQL equivalent |
| Stable OIDs and type lookup, `catalog/object_identity`, `types/{object_id,builtin,schema,enum_type}` | catalog/object_identity, server/pgwire/connection/codecs, engine/executor/filter/enum_functions | oid_{text,index}, type_{parse,oid}, enum_label | — | — | Check known identifiers, type metadata and member identity | Measured | Snapshot loading, named type DDL and catalog SQL belong to later owners |
| Statistics and sequences, `catalog/{storage_metadata,sequence}` | planner/physical/cost, engine sequence execution | histogram_numeric, sequence_{next,exhausted} | — | — | Numeric order independent of lexical order, next value and limit error | Measured | Statistics collection and durable sequence writes involve Midge |

### Deliberate exclusions

* `test_sync`, numeric test hooks and test modules have no production timing path.
  `request/control` declares a trait. Execution policy is in runtime.
* `types/{row,value,vector}` also contain field accessors and constructors.
  Moving already owned fields has no distinct algorithm. The matrix covers
  allocation, cloning, numeric access, key construction and lane conversion.
  `size_input` and `integer_bytea` define error carriers. The actual size and
  byte conversions live outside these modules.
* `catalog/{declarations,operational,projection,projection_reports,retention,column_storage}`
  describe persisted state, options and labels. `catalog/{composite_type,domain_type,enum_type,object_comment,graph_schema,property_graph,role}`
  and `types/{domain,graph_identity}` also perform schema validation, dependency
  walks, grant changes or descriptor rebuilding at DDL/administration time.
  A representative operation needs its catalog snapshot and dependent objects.
  Those operations belong to catalog and DDL review. This checkpoint makes no
  claim about their latency. `types/row_identity` checks two aliases and scans
  the caller's field names for shadowing. Schema width and name resolution
  belong to binding.
* Fixed metadata mappings and forwarding arms in `extended/{operations,numeric_types,temporal_types,network_bit_casts}`
  select the measured kernels. The matrix groups private helpers with their
  public operation. No separate rate is inferred for each helper or each SQL
  function spelling.

### Embedded SQL and measurement design

All three cases run through
[tier3_system_generated_sources](../crates/cassie-e2e/benches/tier3_system_generated_sources.rs)
with in-memory Midge and disabled execution-result caching. There is one
`execute_sql` or converted execution per query unit. The new cases check the
analyzed table-function path and fallback reason before timing, then compare
every returned row, capture the request peak and check retirement. A separate
64 KiB shared pool must refuse the same statement and return to zero. That
negative control is outside the latency window.

| ID | Timed SQL on `generate_series(1,100000) s(value)` | Oracle and path | Status |
| --- | --- | --- | --- |
| `perf.executor.generated_source_limit.100k` | `SELECT value … WHERE value % 2 = 0 LIMIT 16` | Even integers 2 through 32, existing EXPLAIN table function | Measured |
| `perf.core.retained_projection.100k` | `SELECT value, CASE WHEN value % 8 = 0 THEN NULL ELSE value::text END AS label … WHERE value % 2 = 0 LIMIT 1024` | 1,024 ordered rows, every fourth label NULL. Query and shared limits 24 and 12 MiB | Measured |
| `perf.core.text_extrema.100k` | `SELECT min(value::text), max(value::text), count(*) …` | One row `('1','99999',100000)`. Query and shared limits 576 and 288 MiB | Measured |

`engine/app/query_lifecycle` establishes query controls with the runtime
pool. The generated source avoids table scans and the collection-only typed
aggregate. For scalar TEXT extrema, `aggregate_exec/state_input` leaves the
optional key empty, so `aggregate_exec/state` calls `compare_values`.
The text fixture includes the cost of converting integers, evaluating the
aggregate and returning its result. The query timing includes the row check.

Compare identical benchmark revisions in private worktrees. Replace only
core production source with the original for A. Keep all dependencies,
downstream callers and features fixed at the checkpoint for B and any
subsequent candidate. Use smoke solely to check contracts. For decisions
alternate AB and BA for six pairs per affected workload on matched executable
paths. Inspect per-operation medians and p95, throughput, quality, tracked
peak bytes, process RSS and completed work. Repeat unclear comparisons on
fresh paths. Treat local results as evidence for this host only.

### Core optimization targets

The original implementation is A (`fab45a35`, core source from
`3d764419`). The checkpoint is B (`dae5f795`, core source from
`46ba6fa4`). Both ran the same 173 scenarios. Repeated default-profile
comparisons found a 14% improvement for 128 overlapping leases and a 33%
improvement for 128 shared lease transfers. Peaks and query results agreed.
B is the comparison point for additional changes.

| Candidate | Primary goal against B | Related workload |
| --- | --- | --- |
| Skip byte accounting when creating an empty lease | At least 20% lower median time per empty local or shared lease | Nested growth, refusal, rollback, transfer and release |
| Compare normalized text directly | At least 20% lower median time for short and long text comparisons, and 10% lower for 128- and 1,024-value extrema batches | Aim for 5% lower median latency in the embedded text aggregate |

An empty lease keeps its tracker identity and can grow against the same
limits. Text comparison keeps legacy and fixed-width timestamp ordering.
Keep a candidate when at least five of six alternating pairs show an
improvement on the affected workload and the paired median reduction is
above 5% and twice the median absolute deviation of the paired changes.
Inspect p95, operation counts, memory peaks and query results. Repeat
inconclusive measurements on fresh matched paths. Investigate any embedded
query regression above 5% in median, p95 or throughput.

The [PostgreSQL 19.0 baseline](evidence/postgresql-19-baseline-2026-12-19/README.md)
is the comparison for the completed crate-by-crate pass. Use the existing
local workload tiers to evaluate each crate in dependency order.

The [core measurement record](evidence/core-2026-12-19/README.md) includes the
full scenario survey, original comparison and repeat measurements.
