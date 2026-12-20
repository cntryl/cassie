# Benchmark coverage by crate

## Scope of the restart

[PR #1952](https://github.com/cntryl/cassie/pull/1952) starts this review at
`46ba6fa4`. The original benchmark checkpoint is `3d764419`. Work stops after
each crate for review. A benchmark registration by itself establishes no
optimization result. See [how to run the benchmarks](benchmarks.md) and the
[measurement contract](performance-contracts.md#typed-runners-and-timing).

| Order | Crate | Review state |
| --- | --- | --- |
| 1 | cassie-core | Reviewed, accepted for the next crate |
| 2 | cassie-runtime | Reviewed, accepted for the next crate |
| 3 | cassie-sql | Reviewed, accepted for the next crate |
| 4 | cassie-vector | Reviewed, accepted for the next crate |
| 5 | cassie-catalog | Reviewed, accepted for the next crate |
| 6 | cassie-ddl | Reviewed, accepted for the next crate |
| 7 | cassie-embeddings | Reviewed, accepted for the next crate |
| 8 | cassie-expressions | Reviewed, accepted for the next crate |
| 9 | cassie-planner | Reviewed, accepted for the next crate |
| 10 | cassie-search | Reviewed, accepted for the next crate |
| 11 | cassie-binder | Accepted |
| 12 | cassie-maintenance | Accepted |
| 13 | cassie-mutations | Accepted |
| 14 | cassie-storage | Accepted |
| 15 | cassie-executor | Measured, awaiting review |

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

## Runtime audit

The original runtime benchmarks `classify_prebuilt_error` and
`materialize_result_rows/128` exercise two prebuilt errors and 128
one-column strings. They do not measure typed rendering, cache admission,
JSON arena operations or statement lifecycle. The existing engine cache
owners cover warm plan and result hits and cold plan misses. Runtime owns
identity and result residency. The engine owns plan caching and SQL routing.

The only production change between the published checkpoints is
`8c9a9c6f` in `result/rendering.rs`. It avoids taking an empty reservation
for plain rows and preserves each interruption check. Compare the original
file from `3d764419` with the `46ba6fa4` version in the current workspace.
The accepted core changes stay on both sides, including the cheaper empty
lease. The source test specific to returning `None` belongs to the
checkpoint implementation.

### Results, control state and cache

Paths in the first column are under `crates/cassie-runtime/src`.
Paths in the second column identify the production callers. The expanded
workloads use the existing runtime Tier 1 and Tier 2 targets. Result construction
and JSON batches vary 8, 128 and 1,024 inputs. The cases and their independent
checks ran under the default profile on both comparison trees. The
[runtime measurement record](evidence/runtime-2026-12-19/README.md) gives
the benchmark counts, full paired outcomes and final optimization decision.

| Behavior and owner | Callers | Tier 1 | Tier 2 | Tier 3 | Variations and independent oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Prebuilt error class, SQLSTATE, transport descriptors and owned diagnostic input, `error/*`, `diagnostic` | engine statement failure counters, server/pgwire and REST error conversion | `classify_prebuilt_error`, `runtime_descriptor_*`, `runtime_retryable_storage`, `runtime_diagnostic_detail` | `runtime_{numeric_diagnostic,explain_denied,result_canceled}` | — | Plain, canceled, deadline, local/shared budget, numeric input, SQLSTATE and message | Measured | Actual response framing belongs to pgwire and REST |
| Value rendering bounds, `result/rendering` | `result::try_push_values`, server result framing | `runtime_native_{numeric,timestamp,real}_bound` | `runtime_{typed_numeric,typed_temporal,complex_result,typed_denied}` | Typed projection | Narrow and wide plain, native numeric, temporal and binary metadata. Expected text including timezone and failure before allocation | Measured | Formatting kernels under `TypedValue` belong to core. Runtime owns bounds and publication |
| Result row ownership, cloning, metadata and growth, `result`, `column` | engine/executor/execution/result, app/transport/portal, runtime/execution_result_cache | `runtime_clone_result`, `runtime_column_{text,enum_array}` | `runtime_plain_{mixed,wide}`, `runtime_exposure_{shared,foreign}`, `runtime_{rebuild_result,complex_result}` | Generated LIMIT, retained projection, typed projection | Small and large sets, NULLs, wide rows, exact budgets, same tracker and cross-pool, retained peak and complete release | Measured | Actual portal scheduling and framing live outside runtime |
| Parameter shape and value fingerprint, `cache/identity` | engine/app/query_cache_keys and plan lookup | `runtime_parameter_shape`, `runtime_hash_*`, `runtime_plan_key_hash` | Existing engine cache owner | — | Primitive values, long text, nested arrays and JSON, stable semantic keys, exact parameter shapes. Engine Tier 2 uses prebuilt keys | Measured | SQL fingerprints, authorization and search path policies belong to the engine |
| Result residency, recency, eviction, invalidation and pressure, `cache/execution_result` | engine/runtime/execution_result_cache, execution-controls reclaim | `runtime_cache_{hit,miss,recent,oldest}` | `runtime_cache_{lru,reclaim,capacity}`, engine result-hit control | — | Different recency positions, reused payloads, staleness and separate structural ownership. Compare hit/miss counters, result answers, readiness and live charge | Verified recency optimization | Tier 3 keeps result caching disabled. Concurrent fills own same-key replacement because ordinary hits return before store. Engine plan-cache recency is tracked in #1873 |
| Deduplicate result backing when reporting cache footprint, `cache/execution_result::retained_bytes` | engine/runtime/snapshot_metrics | — | Ownership oracle in cache cases | — | Shared and separately admitted backing, key memory and directory capacity | Excluded | Only the engine metrics snapshot calls it in production. The cache workloads check its totals outside timed lookup and store |
| Cancellation, resource and deadline conversion, `controls/execution*`, `request/control_state`, `request/lane_checks` | engine/app/query_lifecycle, executor batch scans and pgwire delegates | `runtime_lane_*`, `runtime_rest_deadline`, `runtime_query_{reserve,refusal}` | `runtime_result_canceled`, `runtime_typed_denied` | Retained projection and typed projection | Ready, canceled, expired query and expired REST controls. Check exact errors and any partial bytes. Core owns timer retirement | Measured | Scheduling and notification latency belong to integration |
| Statement-local proofs, counters, read binding and phase diagnostics, `statement`, `controls/statement*`, `request/{partial_explain,memory_observation,temporal_slot}` | engine source joins, ordered scans, query lifecycle and EXPLAIN | `runtime_statement_read`, `runtime_storage_counter` | `runtime_{statement_snapshot,explain_denied}`, engine statement pipeline | Checked EXPLAIN evidence | Ordered joins, read snapshots, memory refusal and temporal context. Compare independent counters and exact reporting | Measured | Snapshot creation depends on storage and engine. Timezone logic belongs to core |
| Worker admission and counters, `engine_support` | engine runtime shared permits and metrics | `runtime_worker_{acquire,denied}`, `runtime_storage_counter` | `runtime_{statement_snapshot,metric_overflow}` | — | Acquire and deny permits at bounded worker occupancy, existing/new labels and saturation. Check exact capacity and release | Measured | Concurrent worker throughput and REST scraping belong to later tiers |
| Memory wrappers, `memory/*`, `accounted.rs` | engine execution and cache, expressions | `runtime_numeric_input_{radix,exponent}`, `runtime_query_{reserve,refusal}` | `runtime_accounted_rows`, owned/reserved JSON cases | Retained projection | Exact boundaries, source and requesting-query ownership. Verify all charges retire | Measured | Isolated primitive atomics and core retained-value estimates were covered by core |

### Accounted JSON and JSONB

| Behavior and owner | Callers | Tier 1 | Tier 2 | Tier 3 | Variations and independent oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Escape and validate string carriers, `accounted/json_arena/{cursor,raw_decode,raw_validation,string,row_string}` | engine filter raw extraction, ordered JSON, containment and delete | `runtime_json_raw_{utf8,escaped,invalid}` | `runtime_json_{owned_values,reserved_values,invalid}` | JSON projection path | Unicode, escape sequences, long chunks and malformed input. Exact decoded bytes and SQL errors | Measured | Frontend escaping and protocol framing use other owners |
| Canonicalize numbers and order arrays/objects, `json_arena/{number,jsonb_number,raw_number,jsonb_order,jsonb_comparison}` | engine JSONB comparisons, containment numbers and deletion | `runtime_jsonb_number_{plain,exponent,overflow}` | `runtime_jsonb_{canonical,compare}` | JSON projection path | Numeric equivalence, negative zero, exponent scaling, nested mismatches. Literal text and independent ordering | Measured | SQL operators surrounding the runtime conversion belong to expressions |
| Measure and render JSON and JSONB, `accounted/{compact_json,jsonb_text}`, `json/tree_estimate`, `json_arena/{output,jsonb_output,jsonb_array_output}` | engine group state and result conversion, server/COPY | `runtime_json_{serialize,count,estimate}` | `runtime_jsonb_{canonical,array_compact}` | JSON projection path | Capacity, nested object, sparse NULLs, Unicode, escaped strings. Compare serializer bytes and budget before construction | Measured | Measure concrete production adapters to exercise private writer state |
| Retain documents, arena/forest growth, retirement, pointers and ordering, `json_arena/{value,array,object,directory,slots,forest,sources,retirement,document*}` | REST/BIND, JSON_TABLE, engine JSONB cache/expressions | `runtime_json_raw_*` | `runtime_json_{owned_values,reserved_values,refuse,cancel}`, `runtime_jsonb_{inspect,object_keys,object_keys_map,path,compare}` | JSON projection path | Small/large, depth, duplicates/misses, pre-reserved carriers, failure and cancellation. Check exact values, no incomplete result and final memory release | Measured | Private arena transitions have no independent SQL entry point |
| Binary and array input conversions, `json_arena/{document_binary,jsonb_array_envelope,document_text_array}` | server pgwire COPY and binding, engine array casts | — | `runtime_json_binary_copy`, `runtime_jsonb_{binary_copy,array_copy,array_compact}` | — | Header version, bad input, NULLs and nondefault dimensions. Verified output and error status | Measured | Header validation runs within the conversion. Binary transport requires pgwire |

The test-hook pause modules, arena cancellation injections and controlled
parse test shim have no production timing path. Constant-time accessors,
configuration structures and trait declarations are covered at their owning
operations. For timed failures, record the completed operation as an
observed expected error and check the error's classification independently.

### Runtime system mapping and comparison

The embedded generated-source owner already checks `generated_source_filtered_limit`
and `retained_projection`. The plain projection reaches
`executor/execution/result::build_select_result_with_shape` and then
`QueryResultBuilder::try_push_values`. Associate its existing timing with
plain rendering without changing its budget, input or checks.

The bounded `runtime_numeric_projection` checks the native rendering path.
The series publishes `Value::Typed(Numeric)`. Check declared NUMERIC OID 1700,
exact decimal text and the counted output rows. `runtime_jsonb_projection`
uses generated input through `executor/filter/cast_expr` and `accounted/jsonb_text`.
Use nested input and a repeated key, and check JSONB OID 3802 and the exact
canonical result. For both embedded variants record actual access path, shared
memory peak and retirement. Keep execution-result caching disabled throughout
Tier 3.

Use the existing `tier2_subsystem_plan_cache` for plan hits, misses and the
single configured engine result-cache case. The crate's isolated capacity,
lookups and reclaim cases exercise the state object using prebuilt results.
No query executes in those cases. The existing
`tier2_subsystem_statement_pipeline` executes statements against empty tables with result caching disabled. These associations keep statement
orchestration in its production engine caller.

Jev selected the runtime-only restore for the comparator and direct cache
state operations alongside the sole existing cache-enabled engine case.
The baseline survey established the targets below before the cache change.

### Runtime optimization targets

The default-profile survey measured the checkpoint's most-recently-used
entry at 175 ns per lookup with 128 entries, compared with 59 ns for the
oldest entry. The engine result-cache owner measured 730 ns per warm lookup
with 1,024 entries. These inputs expose a forward scan in
`cache/execution_result::touch` before it removes a key and appends that same
key to the recency queue. A key already at the back needs neither operation.

| Workload | Target against the checkpoint | Final result against the original implementation |
| --- | --- | --- |
| Recent hit with 128 resident entries | At least 30% lower median latency | 66.61% lower |
| Existing engine result-cache hit with 1,024 resident entries | At least 50% lower median latency | 94.68% lower |
| Mixed cache lifecycle with 122 repeated hits and 6 older hits | Aim for 10% lower median latency per batch | 14.85% lower |
| Oldest hit, miss, capacity and reclaim | Preserve eviction order and tracked ownership. Investigate median or p95 regressions above 5% on a fresh matched path | Eviction and ownership checks passed. Largest slowdown was 1.25% at p95 for reclaim |

Require at least five faster pairs of six and a median improvement above
both 5% and twice the median absolute deviation for a claimed gain. Keep
the already-measured rendering change as a separate decision against the
original implementation. Fully check phased SQL results, cache-hit counts and
memory retirement in smoke. The new cache change has no cache-enabled Tier 3
case under the existing benchmark contract.

### Rendering checkpoint decision

The expanded pairs and fresh-path repeats do not substantiate the earlier
plain-row speedup strongly enough to keep the separate runtime shortcut.
The legacy one-column case improved about 4% in both sets. The repeat's
median absolute deviation was 2.24 percentage points. Mixed rows improved
by up to 2.26% on repeat, and 1,024 wide plain rows took 2.96% longer. All
embedded median changes stayed below 1%.

Restore the original rendering admission. The accepted core implementation
already admits zero bytes without updating the counters. Preserve one
interruption check per plain value, a zero-size lease, and refusal before
allocating native type renderings. The final six pairs compare the retained
cache shortcut against the original runtime with that restoration applied.

## SQL audit

The [crate's public modules](../crates/cassie-sql/src/lib.rs) expose
syntax carriers, lexical preflight and statement and expression parsing,
identifier and projection keys, AST traversal and attachment mapping,
and declaration validation. Cassie parses from borrowed text spans.
The private scanners have no separate token-stream interface. Cover them
through the public preflight, expression and statement paths.

The existing isolated cases extract a field key from a qualified quoted
reference and read the body of a tagged dollar literal. The former builds
the path during timing despite its `prebuilt_identifier_key` name. The
existing parser timings cover 128 identical parameterized SELECTs, five
qualified-operator chain lengths and 14 application read shapes. Core
converters and engine binding and planning have separate benchmark owners.

The only SQL production change between `3d764419` and `46ba6fa4` is
`516548d9` in `column_identifier.rs`. It builds a field key directly from
the final component and encodes stored spelling directly. The prior paths
built one-component paths for those calls. Both comparison builds include
the accepted core and runtime changes and the same expanded fixtures.

### Syntax and identifier coverage

The first column names files or groups under `crates/cassie-sql/src`. New
isolated cases use `tier1_hotpath_sql` and the `sql_` prefix. New subsystem
cases use `tier2_subsystem_parser` and the `sql_parser_` prefix. The
[SQL measurement record](evidence/sql-2026-12-19/README.md) includes the
104-case survey and the optimization and control comparisons.

| Behavior and owner | Production callers | Tier 1 | Tier 2 | Tier 3 | Variations and independent oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Scan separators, comments, quotes, dollar bodies, Unicode and resource bounds, `parser/{lexical,preflight}` | server simple query and engine session text, parser entry | `dollar_quoted_content`, `dollar_*`, `escape_prefix`, `preflight_*` | Grammar, mixed batch and diagnostics | Generated LIMIT and quoted projection | Tagged and untagged bodies, nonmatching delimiters, UTF-8 and line/block comment boundaries, exact error kinds and nesting boundary | Measured | Internal scanner steps compose inside public calls. Transport splitting belongs to pgwire |
| Parse identifiers, preserve spelling and encode field, namespace, label and row keys, `column_identifier`, `ast_identifier`, `identifier_text`, `projection_slot` | binder aliases and field resolution, engine sort and projection, planner access paths | `prebuilt_identifier_key`, `stored_*`, `field_*`, `full_*`, `namespace_*`, `raw_*`, `parse_*`, `match_*`, label, display, canonical, candidate and slot cases | Identifier keys and wide projection | Generated LIMIT and quoted projection | Unquoted ASCII folding, case-preserved quoted identifiers, punctuation, escaped quotes, invalid path, UTF-8 at the identifier byte limit, exact key and candidate order | Measured | Binder resolution, row lookup and storage have separate owners |
| Count and rewrite positional parameter text, `parser/parameter_text` | engine SQL-level prepared EXECUTE | `parameter_{scan,rewrite}` | AST traversal and mixed batch cover distinct consumers | — | Sparse `$1` and `$12`, quoted and commented text, identifier boundaries, and exact partial replacement | Measured | SQL-level stateful PREPARE/EXECUTE timing belongs to the session owner |
| Parse literal and operator carriers, `parser/{expr,operators,qualified_operators,string_literals,numeric_literals,temporal_syntax,array_subscript,row_predicates,truth_predicates}` | parser projection, predicates, defaults and checks | `literal_*`, `operator_precedence` | Qualified operators, wide projection, nested grammar and diagnostics | Generated LIMIT and typed numeric projection | Associativity, precedence and qualified operators, exact literal values and kinds, nested and malformed input | Measured | Type conversion and operator evaluation are core and expressions work |
| Parse query trees, `parser/{query*,clauses,with_statement,subquery_syntax,graph_table*,json_table*,set_function_source}` | engine scoped parsing and binder query dispatch | — | Existing SELECT and application, grammar joins, nested CTE and set operations, windows, JSON_TABLE, GRAPH_TABLE and wide projection | Generated LIMIT and quoted projection | Multiple relations, aliases, projection widths, windows, subqueries, CTEs and set inputs. Inspect AST structure and parameter slots | Measured | Executing graph or JSON table functions is outside the syntax kernel |
| Parse DML and session statements, `parser/{dml*,merge,copy,truncate,statements*}` | engine session router, pgwire COPY and transaction control | — | Grammar DML and mixed statements | — | INSERT, UPDATE, DELETE, MERGE and BEGIN isolation and access modes, exact variant, body and route | Measured | Mutation application, transaction lifecycle and COPY transport use their owning suites |
| Parse and validate declarations, `parser/{schema*,types*,domain*,enum*,retention,rollups,materialized*}`, `definition_guard`, `default_expression`, `sequence_default` | engine schema binding and recovery, DDL validation, maintenance | Registry and definition operations where concentrated | Grammar table, index, routine, maintenance, invalid declaration, durable validation and mixed statements | — | Constraints, column spellings and types, routine body boundaries and legacy validation. Check accepted definitions and typed rejection | Measured | Schema publishing and persistence belong to DDL, catalog and storage. Pure declarations add no separate timed operation |
| Traverse, map and route syntax, `ast_visit`, `attachment`, `parameter_count`, `statement_routing`, `registry` | binder preparation and attachment, logical planner and dependency inspection | AST parameters, route and registry hit or miss | Preparsed AST traversal, nested attachment rebinding and grammar expression shapes | — | Sparse and repeated slots, nested statements, classification and preservation of serialized syntax during rebinding | Measured | Generated registry metadata and no-op maps have no independent system entry |

### Declaration and storage boundaries

`catalog_declarations`, `declarations` and `composite_unique` carry index
and field metadata and normalize composite constraints. CREATE TABLE and
CREATE INDEX exercise their syntax carriers. Catalog-dependent comparison,
constraint merging and index descriptor construction are composed in DDL,
planner and storage. Leave those timings with the owners that supply
resolved schemas and published index or constraint state. Scope callbacks in
`parser/{domain_scope,enum_scope,type_scope}` borrow catalog lookup provided
by the engine. Type declarations and casts exercise the parser's syntax
path, with callback I/O and catalog resolution covered by those owners.

### Embedded mapping

The existing generated-source LIMIT checks the common SELECT, filter, limit
and generated alias path with warm statement reuse. The quoted projection
alternates two texts across one statement cache slot, checks exact output names
including `Out.Col`, and traverses qualified quoted and unquoted references.
Assert one statement-cache miss per completed query. Compare row values, EXPLAIN
access path, fallback and request peak. Both cases use in-memory Midge and
disable result caching. The existing local-storage column aggregate also reaches
`reference_field_key` and `stored_field_key` in the engine's aggregate
acceleration path even when it reuses a parsed statement. Its exact aggregate
and scan and fallback checks retain their existing owner.

Keep parser, identifier and end-to-end operations distinct in the report.
Issue [#1855](https://github.com/cntryl/cassie/issues/1855) owns repeated
simple-wire parsing in the engine and protocol path.

### SQL optimization targets

The default-profile survey measured 885.60 µs for a 128-column projection,
138.41 µs for a 32-column projection, and 27.85 µs per statement in the
128-statement mixed batch. The profit and loss, balance sheet, and cash
flow application fixtures parsed in 605.77 µs, 1.195 ms, and 1.168 ms.
An independent five-second projection profile recorded 919 top frames in
`pattern_end` and 841 in `find_top_level_span`. The candidate skips a
top-level search only when neither ASCII spelling of the pattern's first
non-whitespace byte occurs in the remaining SQL. Possible matches still
take the original traversal.

| Workload | Target against benchmark checkpoint B | Measured scanner change against B |
| --- | --- | --- |
| Wide projection at 32 and 128 columns | At least 15% lower median latency per statement | 39.37% and 29.21% lower |
| Mixed parser batch | Aim for 10% lower median latency per statement | 36.24% to 37.89% lower |
| Financial application fixtures | Aim for 10% lower median latency per statement | 42.14% to 43.67% lower |
| Lexical, AST, generated SQL and key controls | Preserve exact behavior, request memory and operation units. Investigate median or p95 slowdowns above 5% on fresh paths | Oracles and tracked request peaks matched. The report records the diagnostic and short-identifier repeats |

Claim a gain only after at least five faster pairs of six and a median
improvement above both 5% and twice its median absolute deviation. Test
keyword boundaries, byte offsets, nested expressions, comments, quoted
text, and empty and non-ASCII patterns before retaining the shortcut.
Evaluate the earlier key change separately against the original checkpoint.

The original comparison confirmed the direct field-key change, with a
78.71% lower median for a lowercase stored spelling and a 35.44% lower
median for key generation over 128 mixed identifiers. The final scanner
and field-key combination lowered the 128-column projection's median
24.18% and the freshly parsed embedded query's median 10.81% against the
original implementation.

## Vector audit

The expanded suite measures 38 isolated kernels, 33 subsystem cases and
three previously registered embedded queries. The original owners timed
cosine, dot and L2 at 384 dimensions, plus exact candidate ranking, HNSW
search and IVFFlat probe selection on a 1,024-row fixture. The additions
cover build and maintenance, controlled traversal, validation,
normalization and input distributions. See the [vector evidence](evidence/vector-2026-12-19/README.md)
for the paired results and workload counters.

Between `3d764419` and `46ba6fa4`, the vector-only changes are
`c249aba3` and `a2ac5630` in `brute_force.rs`. They partition the
selected prefix for small k on nonmonotone input, preserving adaptive
stable sorting when the first 16 scores appear ordered. The earlier
exploratory evidence found different outcomes for ordered, shuffled and
tied input. Comparator A restores the original production function and
retains both current tests and the accepted core, runtime and SQL
implementations. All three builds use identical fixture code.

The in-tree users of this exact helper are benchmarks and tests. The
SQL executor streams distances through its separately accounted top-k
heap. The SQL exact and ANN fixtures exercise the shared metrics and ANN
algorithms where the production call graph reaches them.

### Distance and input coverage

Paths below are under `crates/cassie-vector/src`. The Tier 1 and Tier 2
workloads use the existing `tier1_hotpath_vector_distance` and
`tier2_subsystem_vector` owners. Reuse the registered 100,000-row
embedded representatives in `tier3_system_query` for full retrieval paths.

| Behavior and owner | Production callers | Tier 1 | Tier 2 | Tier 3 | Variations and independent oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| L2, dot and cosine, scalar and SIMD dispatch, `{l2,dot,cosine,simd}` | executor exact scan, IVFFlat exact rerank, HNSW traversal and construction | Existing 384D metrics, new 7/8/9 and 1,536D shapes, mismatches, zero cosine and large finite L2 | Exact ranking and ANN queries over varied dimensions | Exact and persisted ANN representatives | Signed coordinates, alignment/tail, zero magnitude, unequal lengths and finite extremes. Compare scalar reference or exact results | Measured | Private SIMD dispatch is exercised through public metric APIs. Local arm64 numbers apply to this build |
| Normalize, narrow, denormalize and copy finite vectors, `normalized`, `lib`, `ivfflat::denormalized_vector` | storage normalized sidecars and centroid math, executor query normalization and ANN rerank | `vector_{normalize,narrow,denormalize,finite}_*`, normalized metrics | 64-vector 384D round trip and controlled ANN paths | Persisted ANN representatives | Zero vectors, signed zero, f32 midpoint and range, nonfinite and bad limits. Check represented bits, magnitude and refusal | Optimized and verified | The textual rounding path currently defines represented bits. A numerical change must prove equivalent values for published sidecars |
| Stable revision tokens and configuration, `source_fingerprint`, `index_options`, `types` | storage index generation and maintenance, SQL and REST index declaration | Source and record token generation, HNSW and IVFFlat options | Ordered payloads and validation or graph builds | Existing index publication setup | Compare exact fixture tokens, row order independence and explicit parsed options | Measured | Tokens track index content. Serialization and generation publication belong to storage |
| Exact prefix selection and score/ID ordering, `brute_force` | Public in-memory helper exercised by vector benchmark owners | — | Existing 1k plus uniquely ordered, monotone, shuffled and tied inputs, varied k | — | Full stable sort oracle, ordered and shuffled suffix, signed zero, tie-break and k boundaries. Compare score bits and ID order | Optimized and verified | Standalone helper has no in-tree SQL/REST runtime call. Streamed exact heap is owned by the executor and storage |

### Index coverage

| Behavior and owner | Production callers | Tier 1 | Tier 2 | Tier 3 | Variations and independent oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| HNSW build, validation and local maintenance, `hnsw/{build,validation,incremental}` | storage persists graph and applies insert, replace and delete | — | Full build, graph check and incremental maintenance | Existing persisted HNSW setup and index churn owners | Multiple sizes and row orders, verify graph shape, live rows and loader boundaries | Measured | Writes, generation fencing and durability belong to storage. Timing build separately establishes graph cost without writes |
| In-memory and loader-backed HNSW search, `hnsw`, `hnsw/controlled` | storage exact candidate loading, SQL filtered and unfiltered ANN, REST/hybrid | Distance and normalization above | Search graph, controlled loader with resource and interruption cases | Persisted HNSW | Exact comparison against deterministic neighbors, recall, candidate and read counts, local reservation retirement, explicit refusal | Optimized and verified | Loader latency and real reads belong to the embedded fixture |
| IVFFlat probes and validation, `ivfflat` | storage and executor compact manifest, list selection and exact rerank | Distance and normalization above | L2 and inner-product list probes, deterministic ties, manifests and absent bounds | Persisted IVFFlat | List and probe widths, empty lists, valid and unusable bounds, assigned counts and selected IDs | Measured | Centroid training and membership writes live in storage. Field predicates and fallback orchestration live in the executor |

The existing 100k SQL vector fixture fixes top-20, L2 and three dimensions.
It disables result caching, requires a supported access path, and verifies
cardinality, memory and read bounds. Persisted HNSW and IVFFlat additionally
check the 0.90 recall floor against exact retrieval and record the index
parameters. The [realistic recall issue](https://github.com/cntryl/cassie/issues/1365)
owns deployment qualification across wider vectors and selective filters.

### Vector optimization targets

The default survey measured 24.58 µs for a 384-coordinate normalization,
96.23 µs for 1,536 coordinates, and 20.71 µs per vector for the composed
384-coordinate round trip. The 512-record controlled HNSW fixture took
22.13 µs per query. Stack samples of the round trip and loaded HNSW both
observed decimal formatting and parsing on the conversion path. The
candidate uses the existing binary narrowing routine for finite
in-range values at normal `f32` magnitude and for signed zero. Nonzero
subnormal-range inputs and exact halfway values retain decimal narrowing.
Bit identity matters for persisted source tokens, reconstructed coordinates
and ranking ties.

| Workload | Target against benchmark checkpoint B | Measured change against B |
| --- | --- | --- |
| Normalization at 384 and 1,536 dimensions | At least 70% lower median latency | 94.35% and 94.17% lower |
| Compose normalization and reconstruction at 384 dimensions | At least 70% lower median per vector | 87.29% lower |
| Controlled HNSW over 512 records | Aim for 15% lower median latency per query | 30.04% lower |
| Embedded exact and ANN | Preserve result shape, access path, recall, fallback, and tracked memory. Aim for 5% lower HNSW query latency. Investigate paired median or p95 slowdowns above 5% | Exact +0.39%, HNSW −4.63%, IVFFlat −2.99%. Correctness and resource observations matched |

Require at least five faster pairs of six and an improvement above 5%
and twice the median absolute deviation for a claimed gain. The
standalone ranking decision is based on its separate six-pair baseline
comparison with the original implementation. That comparison confirmed
26.14% lower latency for 1,024 shuffled candidates and 39.54% lower for
tied candidates, with ordered controls within 5% at the median and p95.

## Catalog audit

The expanded suite contains 41 Tier 1 kernels, 30 Tier 2 cases and three
embedded SQL workloads. See the [catalog evidence](evidence/catalog-2026-12-19/README.md)
for decision pairs, repeats and resource counters.

The existing Tier 1 case measures `LookupScope::relation_search_order`,
which returns an owned list. The Tier 2 case detaches a 128-database
`CatalogState` and checks every database name. Both remain controls.
Neither enters the three call sites changed between `3d764419` and
`46ba6fa4`. In B, the private borrowed iterator is used by unqualified relation
resolution, relation display and visible routine enumeration. Comparator A
restores owned traversal at those three call sites and keeps the current
tests and previously accepted crates in place. B retains the iterator.

`regclass`, `regproc` and `regprocedure` reach these paths through the
executor's `executor/filter/object_ids.rs` and result conversion. Ordinary
table binding uses the separate owned search-order API. The existing
`pg_table_is_visible` implementation compares the row schema to the session
path and does not exercise the iterator. The embedded cases use actual
OID resolution and rendering and a representative catalog discovery query.
Reference rows come from the [catalog support contract](catalog-support.md)
and local fixtures with independently declared object identifiers and names.

### Names, schema and identity

| Behavior and owner | Production callers | Tier 1 | Tier 2 | Tier 3 | Variations and independent oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Search path and relation identity, `lib`, `object_identity`, `object_identity/names`, `user_types` | SQL binding scopes, executor regclass input and result labels, sequence and object-address helpers | Owned order, current schema, identifier escape, relation resolve and label | Mixed object identities with shadowing and varied catalog/path sizes | Generated rows with regclass lookup and rendering | Implicit and explicit `pg_catalog`, repeated entries, early and late hits, exact quoted spelling, missing and cross-database names, known IDs and labels | Optimized and verified | Core canonicalization is already measured by its owning crate |
| Built-in and user routine, type, operator and namespace identity, `builtin_identity`, `object_identity/{routines,user_routines,user_types,enum_types}`, `catalog/function_resolution` | Reg* coercion, binder function input and type resolution, catalog discovery | Built-in lookups, signatures, overloads, array mapping and diagnostics | Multi-schema routines, overload visibility and database scope | Generated rows with regprocedure lookup and rendering | Matched and absent signatures, ambiguity, shadowing, overload order and canonical labels. Compare fixed row IDs and exact argument types | Optimized and verified | Static TSV parsing occurs once per process. The benchmark measures warmed discovery and lookup |
| Schema fields and type descriptors, `schemas`, `catalog/{metadata,metadata_domains,metadata_stored_names,controlled_name}` | Binder fields and types, REST introspection, insert descriptors and graph properties | Read and clone field metadata, declared domain attributes, exact and fallback stored names | Wide schema clone, typed metadata and catalog discovery | — | Plain and quoted fields, first/last/missing, type and case checks, narrow and wide schema clones | Measured | Attribute rows are measured in Tier 2. Row value coercion and complete DDL publication have separate owners |

### State, transactions and discovery

| Behavior and owner | Production callers | Tier 1 | Tier 2 | Tier 3 | Variations and independent oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Revision counters and computed metadata, `revisions`, `catalog/metadata/{cardinality,index_namespace,index_relations}` | Binder, planner index eligibility and constraint discovery, transaction validation | Publication/binding checks and warm derived lookups | Derive metadata on a miss, hit and invalidation | — | Correct revision ownership, returned index/field sets and reuse; check isolated revision domains | Measured | The memo is internal to planning. Physical index reads and cached-plan eligibility are planner and executor paths |
| Controlled snapshots, database selection, schema clone accounting, reconciliation and metadata comparison, `state/capture`, `snapshot`, `catalog/{clone_footprint,metadata/snapshot}` | Session snapshot and catalog overlay, DDL rebasing and publication | Revision and schema lookups above | Detached catalog, mixed scoped and controlled capture, cancellation, memory refusal, delta, rebase and conflict comparison | Embedded discovery preflight verifies repeatable-read visibility | Small/wide catalog, external database churn, added/replaced/removed metadata, retained-byte lease and release, exact conflict outcome | Measured | Timing the Midge write and restart belongs to storage; the public capture methods here operate on the catalog itself |
| Virtual rows, `virtual_views/{relations,pg,procedures,dependencies,shared_dependencies,extensions,timezones,storage,projections,repair,consistency}` | Embedded and pgwire catalog discovery, introspection and administrative queries | Built-in data lookup and schema/field lookup | Database-scoped table rows and attribute row production | Embedded pg_class discovery over several schemas | System and user objects, unrelated databases, NULL/value shape, fields and ordering assertions | Measured | Static supported view layouts and producer-specific operational state are covered by their integration suites. Engine-owned ACL checks, predicate filtering and result shaping are measured only through SQL |
| Graph and type metadata, `catalog/{graph,graph_key_index,graph_resolution,graph_schema,user_type_resolution,composite_reconcile,enum_reconcile,relation_row_type}` | Graph lookup, type attachment and refresh, dependency validation | Descriptor and identity lookup above | Mapped-table graph dependency and graph element identity | Existing graph query owners | Live and wrong-database identities, exact mapped relation and dependency set | Measured | Identity lookup is covered by the object rows above. Graph execution, type alteration and descriptor repair belong to executor, DDL or storage |

Catalog metadata structs for roles, sequences, constraints, indexes,
retention, rollups, projections and repair reports are snapshot inputs and
row sources. The independently measured operations are catalog access,
cloning, comparison and row construction. Authentication, sequence
advancement, SQL declaration processing, scheduler execution, persistence
and Midge activity are timed by their respective owners.

### Catalog optimization targets

The paired checkpoint medians were 280.14 µs per lookup with 128 routines
and 16 databases, 5.83 µs with 16 routines and two databases, and
102.02 µs per label with 512 tables. Five-second profiles observed 475
top frames in database sorting during routine lookup and 862 in two
collection sort comparators during label rendering. The embedded routine
baseline was 260.91 µs per query.

Replace database listing for emptiness with a read of the same catalog
map under its existing lock. For relation display, find the first
case-insensitive canonical name for a matching storage ID and clone that
name. Preserve the old stable tie rule, select before enforcing database
scope, and preserve object-kind precedence. The candidate keeps borrowed
relation traversal. The routine-specific iterator is removed after its
signature-label median regressed 5.03% initially and 6.21% on repeat.

| Workload | Target against benchmark checkpoint B | Measured change against B |
| --- | --- | --- |
| Routine lookup, 128 routines and 16 databases | At least 60% lower median, approximately 112 µs per lookup or less | 87.80% lower |
| Routine lookup, 16 routines and two databases | Aim for 15% lower median | 24.13% lower in the primary comparison. See repeat and quality notes in the report |
| Relation labels with 512 tables | At least 70% lower median, approximately 31 µs per label or less | 99.25% lower |
| Embedded catalog SQL | Aim for 5% lower routine query median. Preserve access path, exact rows, storage, cache, fallback and memory. Investigate paired median or p95 slowdowns above 5% | Routine −4.14%, relation lookup −0.97%, discovery +0.74%. Result and resource observations matched |

A local gain requires at least five faster pairs of six and a median
improvement above 5% and twice its median absolute deviation. The
3.55 ms large `pg_tables` discovery case profiles repeated logical index
snapshot and row work. A change there needs a separate check of materialized
view publication and legacy index history.

## DDL audit

The suite covers 35 Tier 1 kernels, 28 Tier 2 subsystem cases and two
embedded statements. The paired measurements, compatibility evidence
and remaining controls are recorded in the
[DDL evidence report](evidence/ddl-2026-12-19/README.md).

The existing isolated kernel assigns a generated composite primary-key
name to two prebuilt members. The existing subsystem case clones a
128-field constraint set and drops a different explicitly named UNIQUE
constraint for each operation. These are retained controls. The previous
optimization at `9fa9737e` changes two helpers in
[`constraint_lifecycle.rs`](../crates/cassie-ddl/src/constraint_lifecycle.rs).
It scans primary-key members once and transfers the generated string to
one of them. For unnamed constraints, it tests the requested final suffix
before constructing a generated name. A comparator restores the original
production file from `3d764419` with the current tests and accepted crates.
B retains both changes from `46ba6fa4`.

`cassie-ddl` operates on constraint declarations, parsed names, stored SQL
text and dependency metadata. The engine binds statements, validates rows,
updates catalog state and publishes through Midge. The two earlier
optimizations reach embedded `ALTER TABLE ADD PRIMARY KEY` and
`ALTER TABLE DROP CONSTRAINT` through `schema_constraint_helpers`.
The Tier 3 design times constraint lookup on a loaded table and verifies
composite-key addition and cleanup in a disposable SQL preflight. Physical
backfill would dominate a timed composite-key cycle on the large fixture.
The timed SQL looks up two absent names in a shared 100,000-row table
with 33 stored constraint declarations. `absent_target` has no generated
kind suffix. `absent_unique` has a matching kind suffix and no matching
relation or field. Both return the ALTER TABLE command and zero rows.
Fixture population uses the existing index-free native bulk insert path
outside timing. As in `tier3_system_graph`, the in-memory fixture uses a
2 GiB native storage budget and a 512 MiB memtable. The DDL query memory
limit remains 128 MiB. Row count checks and exact index and constraint
comparisons also run outside timing.

### Constraints and dependencies

| Behavior and owner | Production callers | Tier 1 | Tier 2 | Tier 3 | Variations and independent oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Generated primary-key names, index attachment and required-index checks, `constraint_lifecycle` | ALTER TABLE ADD constraint, UNIQUE USING INDEX and DROP INDEX | Unnamed pair, sparse composite, named first/last, singleton and index rejection | Composition of name assignment and index attachment over existing declarations | Embedded composite-key preflight | Exact generated names and ordinals, explicit key preservation, eligibility and attached-index diagnostics | Measured | Index backfill and physical reads use engine/storage owners |
| Constraint matching, drop and release, `constraint_lifecycle` | ALTER TABLE DROP constraint and index cleanup | Generated and explicit name hit, wrong suffix, same suffix miss, required missing | Owned declaration drop, primary and unique indexes, pruning and cleanup | Both absent-name embedded constraint lookups | Case folding, quoted names, composite keys, `IF EXISTS`, independent declaration, retained NOT NULL and release sets | Verified | Midge publication and index reclamation belong to storage. The subsystem measures the owned plan and catalog-policy effects |
| Single field metadata edits, `lifecycle/field_constraint_set` | Sequence defaults, identity, storage and compression through engine `sequence_command::mutate_field_constraint` | — | — | Existing sequence, identity and column-storage integration tests verify the updates | Matching stored identifier, retaining populated records, insertion and removal | Excluded | Each edit does one declaration lookup and replaces or removes one record. End-to-end cost includes the engine's complete constraint-set read, validation, Midge save and catalog registration. Those ALTER workflows belong to their engine owners |
| Foreign-key removal, target rewrites and dependent declarations, `constraint_lifecycle` | DDL table, key and column changes through `schema_foreign_keys` | — | Ordered dependency walks with early/late/miss, cascades, rewrites and cleanup | Existing transaction and constraint integration suites exercise orchestration | Inbound references, alternate keys, qualifier and quoting, self-reference exclusions, exact ordered dependency sets | Measured | FK row validation, mutation cascades and transactional persistence belong to engine/mutations/storage |
| Graph-dependency guards and mappings, `lifecycle/property_graph_dependents` | Drop table or column, change type, remove a backing key and rename relations | Schema and identifier kernels above | Guarded metadata batch and mapped table rewrite | Mapped graph workloads exercise the graph contract | Bound/unbound keys, mapped and unrelated columns, exact allowed results and dependency diagnostics | Measured | This crate classifies catalog mappings. Graph expansion and traversal have separate owners |

### Stored declarations and type alterations

| Behavior and owner | Production callers | Tier 1 | Tier 2 | Tier 3 | Variations and independent oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Relation text fast checks, token and chain discovery, qualifier and name rewrites, `sql_text_tokens`, `lifecycle/{relation_reference_text,schema_object_names,schema_qualifier_rewrite}` | ALTER TABLE/SCHEMA rename and SET SCHEMA; bound stored views and routine declarations | Plain, quoted, multi-component, comments, miss, cast and qualification | Batch of dependent stored definitions with parsed relation prefixes, map rewrites | Existing schema mutation integration tests provide semantic coverage | Exact changed byte ranges and resulting SQL; protect literals/comments/aliases/sibling qualifiers; check source filter | Measured | The Tier 2 batch isolates rewriting. An embedded rename also measures dependency discovery, definition rebinding and catalog publication in the engine |
| Composite attribute rewrite and ambiguity, `lifecycle/composite_field_rename`; domain constraint and cast changes, `lifecycle/domain_constraints`, `domain_view_text` | ALTER TYPE attribute rename and ALTER DOMAIN, composite and domain view attachment | Quoted field selections, ambiguity, cast spellings, domain constraint changes | Dependent view and constraint workflows with expected output labels and types | Existing typed alteration suites exercise publication; embed real rewrite when selected for optimization | `CAST` and `::`, quoted and escaped literals, repeated matches, ambiguous ownership, expected SQLSTATE | Measured | Descriptor publication, dependency lookup and application of changed types belong to catalog/engine |
| Enum labels and stored enum references, `lifecycle/{enum_labels,enum_descriptor_reference}`, `enum_view_text` | CREATE or ALTER TYPE, dependent view references and enum label changes | UTF-8 byte boundary, enum cast/literal recognition | Multi-label validation and nested descriptor search | Existing named-enum SQL tests exercise ALTER semantics | UTF-8 validity, duplicates, nested type IDs, exact unaffected text | Measured | Catalog metadata rebuild and row storage rewrite use separate owners |
| Index ordering eligibility, `lifecycle/index_key_order` | Index probe canonicalization and SQL ordered reads in the engine | Scalar and domain equality, supported and unsupported sort types, missing type | — | Existing ordered-index correctness cases | Compare documented value-order and equality rules for supported types | Measured | The helpers classify a type with a constant-size branch. Encoded keys, index probes, fallback filters and ordered scans belong to storage and executor |

### DDL optimization targets

The preregistered targets use six alternating default-profile A `6e4a3d76`
and B `4ecc9585` pairs at matched executable paths. Targets are
latency reductions against B, with unchanged result and state oracles.
The p95 summarizes measured sample means per completed operation.

| Workload | A median / p95 | B median / p95 | C median goal |
| --- | ---: | ---: | ---: |
| Tier 1 same-suffix miss | 3.113 µs / 3.138 µs | 1.444 µs / 1.452 µs | ≤0.866 µs (40% lower) |
| Tier 2 generated drop, 128 fields | 97.213 µs / 98.652 µs | 33.889 µs / 35.256 µs | ≤22.028 µs (35% lower) |
| Tier 2 same-suffix miss, 128 fields | 98.036 µs / 99.407 µs | 33.352 µs / 34.328 µs | ≤20.011 µs (40% lower) |
| Tier 3 same-suffix miss, 100,000 rows | 68.357 µs / 68.697 µs | 53.978 µs / 54.332 µs | ≤49.660 µs (8% lower) |

The wrong-suffix statement estimates the embedded cost after removing
most generated-name work. It provides the reference for the smaller
Tier 3 target, where parsing, coordination and result handling still run.

The candidate is a private generated-name matcher inside
`plan_constraint_drop`. It reuses the full kind suffix and matching
field slice for index selection and declaration edits. The existing
local table parser supplies identifier semantics and explicit aliases
use the same ASCII-only equality. Index precedence, inactive flags,
diagnostics and the query resource limits continue to follow the
existing plan.

Require at least five faster pairs out of six and a median effect
above both 5% and twice the median absolute deviation for a speed
claim. Repeat controls with more than 5% median or p95 slowdown
or inconsistent quality. Keep the index-attachment and wrong-suffix
paths as controls and record the singleton key case separately.

## Embeddings audit

The suite covers nine Tier 1 kernels, 17 Tier 2 subsystem cases and two
embedded statements. Results, path evidence and timing controls are recorded in
the [embeddings evidence report](evidence/embeddings-2026-12-19/README.md).

The inherited kernels measure eight short query texts at 768 dimensions
and one batch of 32 short documents at 768 dimensions. The only
production difference between the published checkpoints is in
`local/provider.rs`. B constructs the common SHA-256 input prefix once
per embedding and evaluates counters using the existing library, keeping
the vector representation and normalization. A restores the original
implementation while retaining the current compatibility tests and
the accepted upstream crate changes.

The engine constructs providers in `app/embeddings.rs`. Source-derived
vector writes use `app/vector_write.rs` and text vector search uses
`app/vector_search/cache.rs`; the latter can serve a previously computed
embedding. Existing SQL vector and opt-in Tier 5 workload benches often
supply precomputed vectors, so their retrieval latency alone does not
establish provider generation costs.

| Behavior and owner | Production callers | Tier 1 | Tier 2 | Tier 3 | Variations and independent oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Deterministic local generation, output conversion and normalization, `local/provider.rs` | Source-derived vectors and uncached query embeddings | Existing 768-dimension query plus single-output, partial-output, short and long input, Unicode and both domains | Existing 32-document case plus small, mixed large and controlled batches | Embedded source-derived SQL UPDATE on a populated table | Check bit representation against the original one-shot reference, exact order, dimension and finite unit length | Verified | Every generated vector exercises normalization. Its private degenerate-output fallback is suitable for a focused correctness oracle if normalization changes |
| Provider setup and empty input, `local/provider.rs`, `{openai,compatible,tei,ollama,voyage,cohere}/provider.rs` | Cassie startup and provider trait calls | Local empty-text input and untimed admission control | Empty-batch preflight and live loopback providers with explicit configuration and request counts | Engine startup and configuration tests | Invalid models, dimensions and batch limits use existing correctness tests; an empty batch produces no requests | Measured | Client construction and wiring run at startup. Fixture setup remains outside request timing |
| Request preparation, chunking and response mapping, remote provider modules | Embedding provider trait dispatch for query and document generation | — | Deterministic bound loopback requests for all six adapters | Embedded provider integration tests exercise routing and write admission | Payload options, uneven final batch, order, independent known vectors, exact request counts, response format families | Measured | Shape construction, serialization, HTTP and decoding are private pieces of the process. Tier 2 exercises them together. Third-party inference and WAN latency are outside the host comparison |
| Response body bounds, lossy UTF-8, error excerpts and value validation, `response.rs` and remote provider modules | Every remote success or error path | — | Body size, indexed reordering, duplicate-index and over-limit failures, sanitized excerpt | Existing response-limit and provider integration tests | Declared and streamed bounds, exact returned vector order, duplicate index, complete capped excerpt | Measured | The reader depends on the HTTP response stream. Existing correctness cases exercise dimension, count and finiteness rules. The loopback suite exercises UTF-8 conversion as part of body decoding and excerpt formatting |
| Retry classification, deadline, backoff and active work retirement, `provider.rs` and remote provider modules | Controlled query calls and provider retries, inherited trait defaults | Untimed local admission oracle | Controlled remote operation, request counts, admission and retirement | Existing synchronized remote cancellation and deadline tests | Distinguish no network work on admission denial, exact result or error, worker count retired | Measured | The measured loopback scenarios use zero retries. Existing semantic tests cover retry exhaustion, deadline clamping and active cancellation. These wait-based behaviors lack an independent kernel timing |
| Typed error bridge, `error.rs`, `runtime_error.rs`, and payload wrapper, `types.rs` | Provider callers, query and REST error reporting | — | Exact success and failure oracles above | Integration tests assert the exposed error | Preserve error category, message and dimension metadata | Excluded | The wrappers have no independent processing loop. Conversion occurs on the measured or verified provider paths |

### Embeddings optimization targets

Targets were set from six alternating default-profile pairs on A
`117e2f6c` and B `a15d8642`. The existing prefix reuse improved the
long embedded write by 31.22%. The short one-block query changed 0.43%
and the short embedded write changed −1.51%. The previous optimization
is retained while the candidate removes redundant work in local vector
construction.

| Workload | A median | B median | C median goal |
| --- | ---: | ---: | ---: |
| One digest group, 8 dimensions | 46.936 ns | 47.184 ns | ≤43.409 ns (8% lower) |
| Medium query, 768 dimensions | 16.173 µs | 2.470 µs | ≤2.223 µs (10% lower) |
| Long query, 1,536 dimensions | 227.022 µs | 6.075 µs | ≤5.589 µs (8% lower) |
| Long document batch, per document | 108.386 µs | 5.355 µs | ≤5.087 µs (5% lower) |

The remaining local CPU includes producing coordinate groups and
normalizing the finished vector. The candidate writes complete groups
as groups, truncates only the final group and moves the existing digest
state into that final calculation. It keeps the original scalar
normalization and library input bytes. Jev favored this scope with
probability 0.72. The compatibility lead calls for an explicit oracle
for whole and partial groups across both domains.

Require five faster pairs out of six and a paired median effect above
5% and twice the median absolute deviation for performance claims. Both
embedded updates serve as controls on overall latency and query memory.
Repeat controls with more than 5% median or p95 slowdown or inconsistent
quality. The embedded path includes indexed write preparation and result
construction, so the local generation targets stand on their own.

## Expressions audit

The suite adds 51 Tier 1 kernels, eight Tier 2 batches and two embedded
queries. Together with the two inherited cases it contains 63 scenarios.
The [expressions report](evidence/expressions-2026-12-19/README.md) records
paired latency, p95, throughput, memory and correctness evidence for the
original implementation, the existing PR change and the retained parser.

The inherited cases are the escaped LIKE kernel `like_prebuilt_escape`
and a batch of 128 signed decimal inputs in `numeric_template_eval`.
The only expressions production delta from `3d764419` to `46ba6fa4`
is [the numeric-template parser](../crates/cassie-expressions/src/eval/number_format.rs).
B skips the uppercase template copy and delays the `PR` search until
a parenthesis could affect the sign. A restores the earlier production
body while keeping the current module tests and accepted upstream crates.

The crate owns scalar kernels and controlled adapters. The engine owns
row dispatch, temporal presentation, full JSON containment walks,
general conditional evaluation and complete grouped queries. The matrix
maps the crate's modules to their callers and the available measurement
or correctness coverage.

| Behavior and owner | Production caller | Tier 1 | Tier 2 | Tier 3 | Variations and independent oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Numeric template parsing and Roman conversion, `eval/number_format` | Engine `temporal_functions::evaluate` dispatch for `to_number` | Short signed decimal, parentheses with and without PR, folded Roman, wide values and long templates, invalid input | Inherited signed decimal batch and composed masked numeric evaluation | Numeric projection and mixed grouped SQL over qualifying rows | Exact mantissa/scale or decimal spelling, sign and diagnostic, ASCII directive matches within Unicode templates | Measured | The NUMERIC representation and generic arithmetic belong to core |
| Numeric and lexical comparison, `values/{semantic,numeric_comparison,numeric_validation}` | Engine predicates, sorting and join comparisons; binder/planner classification | Integer/float boundaries, mixed decimals and scale, signed zero, special floats, text length and Unicode | Numeric projection and semantic grouping | Projected and grouped SQL | Exact ordering and equivalent decimal keys; validation errors in numeric cast and typing tests | Measured | The core comparison kernel has its own audit. Binder and planner own the AST classification paths |
| SQL mathematical operations, `math`, `math/special` | Scalar function dispatch and admitted numeric-power callback | Numeric rounding, floating power and width buckets | — | Existing SQL function and resource tests | Exact outputs where representable, IEEE special cases and typed errors | Measured | Big-number power scratch and query ownership use the engine callback, with correctness coverage there |
| Text-family matching, `like`; binary conversions, `encoding`, `eval/bytea_codec` | LIKE predicates, encoding metadata and bytea functions | Exact, prefix, suffix, contains, multibyte escape and multiple wildcards; hex decode and base64 encode | LIKE and numeric projection composition | LIKE predicate in grouped SQL | Exact hits and misses, Unicode and varying string lengths; bytea escape diagnostics in SQL integration tests | Measured | General case conversion, string dispatch and collation live in the engine. Encoding-name lookup is a bounded metadata mapping |
| Regex compilation, matching, count, replace, SIMILAR translation and resources, `regex` | Regex scalar functions and planner-lowered quantified predicates | Flagged Unicode predicates, start-position counts, captured replacement, SIMILAR translation and budget refusal | — | Existing SQL regex, escape, cancellation and resource integration tests | Exact matches, count, captures and replacement, bounded error and release | Measured | Compiler backends are exercised through the scalar calls. Nullable arguments and cancellation also have semantic tests |
| JSON documents, numeric containment and mutation paths, `json`, `json_unique_keys` | Engine JSON constructors/functions, containment number comparisons and deletion | Text equality, duplicate-key checks, raw lookup, numeric equivalence and mutation | Document projection and semantic grouping | Existing JSONB numeric and semantic-key SQL tests | Object order, number scale, nested arrays, missing fields and exact errors | Measured | Whole JSON containment and SQL path dispatch live in the engine. Canonical output uses accepted core/runtime formatting |
| Arrays, typed coercion and copying, `values/{array,context,primitive_copy}` | Bind parameters, casts, array I/O and semantic sorting | Text arrays, multidimensional bounds, NULL elements, quoting, typed comparison and primitive copy | Mixed semantic grouping and coercion | Existing typed array SQL and wire tests | Exact lower bounds, element order, NULL and retained byte checks | Measured | Wire conversion and row materialization have separate runtime/server owners |
| Temporal parsing, casts and interval template validation, `values/controlled_temporal`, `values/context`, `interval_template` | Query-controlled casts and binds, engine format functions | UTC and shifted timestamps, interval parsing and template validation | Mixed temporal casts and resource checks | Existing wire and temporal SQL contract tests | Equivalent instants, session-sensitive values, budget/refusal and returned type | Measured | Calendar interpretation and format rendering are core/engine operations |
| Semantic key construction, retained size, hashing/grouping and ordering, `values/{semantic,semantic_index,executor_semantic}` | Grouping, aggregate DISTINCT, sort and join, record and JSONB keys | Scalar, record, JSONB and array keys; estimates, comparison and set lookup | Mixed grouping with duplicates and distinct keys, resource retirement | Grouping and exact ordered results over mixed projected SQL | Cross-type equality and order, exact group cardinality, retained bytes and release | Measured | Generic SQL sorting algorithms and executor dispatch belong to a later crate |
| CASE, COALESCE, Boolean short-circuit and NULL propagation | Engine predicate and projection dispatch | — | Composed filtered rows and nullable projections | CASE/COALESCE and mixed predicates in embedded grouping | Guard an invalid branch, verify selected values, NULL identity and exact sorted groups | Measured | Embedded SQL exercises the engine's conditional dispatch |
| Scalar function signatures and eligibility, `functions` | SQL declarations, binding, aggregate classification and planner folding | — | — | Existing binder, scalar dispatch and integration coverage | Selection and diagnostic unit tests | Excluded | The crate's signature tables and AST inspection select functions. Recursive binding and planning use their own benchmark owners. Hash primitive execution lives outside this crate |

### Expressions optimization targets

Six alternating pairs on identical fixtures found that B sped up short
numeric templates by 24.32% at the paired median. It slowed the long
Unicode template by 72.54% and the long template with parenthesized input
by 159.47%. Each long case was slower in all six pairs. Both SQL cases
had changes below 1% at the paired median and p95. The target is to keep
the common-input gains and recover the original long-template cost.

| Workload and unit | A median | B median | Candidate median goal |
| --- | ---: | ---: | ---: |
| Short decimal, per operation | 51.08 ns | 38.77 ns | ≤32.95 ns |
| Parenthesized decimal with PR, per operation | 54.04 ns | 39.61 ns | ≤34.85 ns |
| Long Unicode template, per operation | 63.52 ns | 109.76 ns | ≤63.52 ns |
| Long template with PR, per operation | 71.16 ns | 184.73 ns | ≤71.16 ns |
| Inherited decimal batch, per operation | 64.90 ns | 54.42 ns | ≤48.98 ns |
| 512-row mixed numeric projection, per row | 48.64 ns | 43.18 ns | ≤41.02 ns |

Count a performance gain when at least five of six pairs improve and
the paired median effect reaches 5% and exceeds twice the median
absolute deviation. Repeat inconclusive results at fresh matched
executable paths. Guard wide numeric parsing, invalid input and both
embedded SQL workloads against a repeatable median or p95 slowdown
above 5%. The embedded B medians were 2.037 ms and 2.234 ms. Preserve
256 indexed candidates, 256 and three returned rows, identical peak
query memory, and zero cache hits or fallbacks.

Stack samples put the long-template cost in `to_number` and the common
decimal cost in that function, allocator calls and BigInt radix parsing.
Jev favored keeping the short template check, finding candidate letters
with standard-library string search on long templates, and accumulating
coefficients in a machine integer when the input length proves they fit
(0.60). Keep arbitrary-precision parsing for longer inputs and retain
the existing Roman converter. The focused probes cover adjacent and
overlapping directives, UTF-8, the short-input length boundary, sign,
scale, large coefficients and the established error text.

## Planner audit

The suite contains 38 scenarios, including 36 new cases. The
[planner report](evidence/planner-2026-12-19/README.md) records the
original benchmark, the previous optimization, the revised exact order
selection and the longer-batch qualification for the three targeted
join cases.

The inherited kernels compute a live CTE mask for a single source and
reorder three relations with row counts of 1,024, 128 and eight. Both
prebuild their syntax. The join case also times cloning the source for
the call because the optimizer consumes it.

The engine-owned `tier2_subsystem_binder` also runs logical planning on
128 prebound statements and physical planning on their prebuilt logical
plans. Its physical fixture uses the default empty index and statistics
inputs. The planner-owned suite adds the statistics-sensitive and
operator-eligibility paths around those general constructors.

The planner production delta from `3d764419` to `46ba6fa4` moves
flattened relations into the rebuilt join rather than cloning them a
second time. The earlier flattening still clones the input leaves and
ON predicates. A restores only the old production `optimizer.rs`. B
uses the existing move and the current tests. The exact enumerator
considers up to eight ordinary inner collection inputs. The greedy
planner handles larger eligible trees. Explicit aliases, outer joins
and `USING` are eligibility boundaries. A diagnostic enumeration label
does not establish that a particular query reordered its sources.

| Behavior and owner | Production callers | Tier 1 | Tier 2 | Tier 3 | Variations and oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| CTE reachability, `SelectParts`, `Walk`, `used` | Engine `cte_reachability`, execution dispatch and cache classification | Empty, unused and live definitions, nested scopes, transitive references and memory refusal | Logical plans carrying CTEs | Existing CTE scope, execution and cancellation tests | Exact live mask, shadowed names, depth and refusal behavior, reservation release | Measured | Inlining, materialization, recursive execution and cache decisions belong to the engine |
| Logical SELECT shaping and route validation, `logical` | Engine `planner::logical`, prepared and ordinary query planning | Bound and expression admission | Set operations, ordered pagination and wide projections | Embedded query planning and planner command tests | Output ordering and types of logical nodes, bounds, projections and command dispatch | Measured | Data definition and mutation execution use their owning crates. Small command carriers use contract tests |
| Join legality, predicate placement and source rebuild, `optimizer` | Engine optimizer, binary and multi-input join planning | — | Three to nine relations including exact and greedy limits, legal and ineligible trees | Explain and execute an eligible multi-relation join | Exact order and full ON expressions, qualified names and preserved ineligible input. Equal-cost ties use existing correctness tests | Measured | Executor join algorithms, sort, buffering and probes have their own benchmarks |
| Join cardinality, exact and greedy cost, `optimizer/{cost,inputs}` | Inner join order and plan-visible estimates | — | SELECT planning with selective, connected and sparse-statistics joins across the exact-to-greedy boundary | Explain a selective join and verify statistics | Independent order and predicate oracle. Checked overflow and stable ties are covered by optimizer tests | Measured | Private scores are measured through enumeration. Statistics collection and hydration belong to catalog and storage |
| Scalar field and expression access, nullability, numeric and partial predicate proofs, `physical/{scalar_paths,numeric_comparison,partial_index}` | Physical selection, index read planning and applicability checks | Seek, composite equality or range, ordered access and nullability, expression and partial proofs | Candidate selection and fallback | Existing indexed SQL and planner access checks | Exact path, prefix and residual filter, positive and conservative-negative proofs | Measured | Runtime scans and persisted index keys have separate ownership |
| Statistics, candidate scoring and feedback policy, `physical/{cost,index_selection,adaptive,source_identity}` | Engine physical planning and bounded adaptive resolution | Guarded adaptive selection | Index choice with sparse and selective statistics, multiple candidates | Embedded EXPLAIN and indexed SQL | Exact numeric estimate and decision, confidence, budget and unavailable inputs | Measured | Feedback ingestion, TTL, cache invalidation and policy publication belong to the engine |
| Read, projection, pagination, join execution strategy and top-k shape, `physical/{read_paths,join_paths,state}` | Engine dispatch and projection | Predicate and scalar index ordering shape | Physical SELECT construction | Existing embedded query and new join paths | Exact access metadata, explanation and result. Early-stop and pagination correctness use planner tests | Measured | The executor owns materialization and operating strategies. Physical state enums are metadata carriers |
| Aggregate and specialized operator eligibility, `physical/{aggregate_accel,aggregate_detection,column_batches,feature_flags,time_series}` | Engine aggregate, column, search, vector and time-series dispatch | — | Aggregate, column and specialized plan selection | Existing checked read-path and subsystem SQL scenarios | Eligible versus rejected, exact selected index and operator, independent results where executed. Time-series selection supplies an index to runtime dispatch | Measured | Search ranking, vector retrieval, bucket scans and aggregate processing use their owning crates and end-to-end scenarios |

### Planner optimization targets

The six-pair comparison of B against A measured paired changes of
−2.85% for the inherited three-input join, −2.73% for the selective
three-input join and +0.96% for exact eight-input planning. Stack samples
put most of the latter in predicate readiness and prefix scoring. The
first proposed prefix bound cannot prune unfinished prefixes for the
six- and eight-input row-count targets. Their full product already
exceeds every unfinished prefix cost. Jev
favored the exact row-count order for five through eight inputs without
usable selectivity (0.96). The finite minimum sorts by row count,
followed by lexical label and input order for ties. If the minimum
saturates, all orders tie and lexical label and input order determine
the winner. Selective costs and greedy planning keep their existing
rules.

| Workload | A median | B median | Candidate median goal |
| --- | ---: | ---: | ---: |
| Six connected inputs | 88.36 µs | 89.05 µs | ≤66.79 µs |
| Six inputs with a deferred whole ON | 78.34 µs | 78.14 µs | ≤58.60 µs |
| Eight inputs, exact search | 7.096 ms | 7.168 ms | ≤3.584 ms |

Require five faster pairs out of six, with a paired median gain of at
least 5% and above twice the median absolute deviation. Use fresh
matched paths to repeat inconclusive or adverse timings. Guard the
three- and nine-input paths, CTE controls and both embedded statements
against a repeatable median or p95 loss above 5%. The B medians for
cold EXPLAIN and the cold SELECT were 5.612 ms and 205.653 ms. Preserve
the selected order, predicates, rows, storage and cache observations,
and tracked query-memory peaks.

## Search audit

The primary suite has 38 scenarios. It adds 21 Tier 1 kernels, 12 Tier 2
subsystems and two embedded cases. The existing plain full-text workload
provides an additional embedded control. The [search report](evidence/search-2026-12-19/README.md)
records the three source checkpoints, paired results and timing controls.

The original benchmarks time default tokenization over eight short
documents, a sum of eight BM25 term scores and the union of two
disjoint postings lists in a 2,048-document in-memory index. The
existing `full_text_query/100k` benchmark belongs to the embedded engine
and retrieves 20 rows from a persisted default full-text index. Its
posting scans run through the Midge adapter. The three crate-owned
scenarios keep their existing fixtures and operation units.

The only search production change from `3d764419` to `46ba6fa4` caches
the default analyzer inside `tokenizer::tokenize`. A restores the
original per-call analyzer construction and preserves the current
regression tests. B uses the cached analyzer. The direct production
caller is `simple_search_score` in engine `executor/filter/search.rs`,
when terms scoring has no search context. Query compilation, document
indexing, contextual scoring and snippets use explicit analyzer
configuration. The Tier 3 comparisons exercise both SQL paths and
use independent result and access checks. The ranked query combines a
phrase with a stop-word gap, a term prefix and an exclusion. It checks
the exact ranked rows and source highlights. The computed score query
uses a named scalar index to select its input, then scores the computed
text with repeated terms and no corpus statistics. Both use a fresh
100,000-row memory-mode fixture with result caching disabled.

| Behavior and owner | Callers | Tier 1 | Tier 2 | Tier 3 | Variations and correctness oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Default tokenization and reusable analyzer, `tokenizer`, `analyzer`, `tokenized_text` | Expression-based terms scoring, query preparation and text analysis APIs | Short and long ASCII, Unicode and stop-word inputs | Mixed document analysis | Computed SQL score with no search context | Exact ordered tokens and scores, repeated query terms, punctuation and empty input | Measured | The owning engine chooses the index and SQL expression route. The tokenized-text convenience wrapper adds no independent computation |
| Analyzer normalization, positions and spans, `analyzer` | Index writer, plain and query-mode matching, snippets and stored analyzer options | Standard and whitespace split, case and accent folding, stop words, stemming, synonyms and source byte spans | Mixed positioned and normalized documents | Indexed compound query with snippet projection | Combining marks, dotted I, original spans, skipped stop-word positions, stable analyzer identity | Measured | Analyzer validation and serialization are setup paths. Their bytes and option diagnostics remain covered by correctness tests. Persisted rebuild and live ingestion already have a Tier 5 owner |
| BM25 and highlight rendering, `bm25` | Standalone score, full-text ranking and snippet functions | Term and document statistics, zero or invalid normalization inputs, Unicode highlights | Composed query matching and highlight extraction | Existing plain search and ranked compound retrieval with snippet | Exact scores or explicit numerical tolerance, rank and stable row identities, source slices | Measured | Corpus statistics and final result ranking belong to the storage and execution paths |
| Grammar, compilation and retained query shape, `query/{parse,compile}` | Planner, search projection and persisted retrieval | Terms, quoted phrase, Boolean, escaped prefix and invalid input | Mixed parse/resolve/evaluate workloads | Ranked compound search | Syntactic and term limits, exact positive terms, positioned phrase and classified errors | Measured | The retained-size tree walks support request accounting in the engine and storage callers. Embedded cases observe the resulting request peak. Constant-time error translation is covered by `runtime_error` tests and SQL checks |
| Vocabulary and positional evaluation, `query/{resolve,eval,expand}` | Persisted postings matcher and scan fallback | Phrase and prefix compilation | Sparse and dense expansions, refusal, Unicode typo, Boolean and phrase evaluation | Ranked compound search against real postings | Exact expansions, limit classification, matching offsets and excluded candidates | Measured | Persisted term enumeration and position reads are timed at the SQL boundary. The in-memory fixture provides a known vocabulary and document positions |
| In-memory inverted index, `inverted_index` | Crate API and benchmark fixtures | — | Construction, replacement and overlapping or disjoint candidate union | — | Exact candidate IDs, term counts, removal, sparse and dense overlaps | Measured | Direct posting lookup is a map accessor covered by the fixture checks and candidate union. The Midge adapter maintains persisted postings independently |

### Search optimization targets

Six alternating pairs measured a 12.50% latency reduction for the
inherited default-tokenizer batch, 25.23% for short ASCII and 18.28% for
Unicode. The existing analyzer cache earns credit on the direct path.
The same comparison moved the ranked SQL median +0.59% and the computed
score median −1.25%. Both SQL workloads retained their rows, scope and
peak query memory.

The ASCII occurrence profile had 534 top frames in `fold_with_origins`
and 748 in the character append it calls. The positioned-analysis
profile concentrated on token iteration, stop-word lookup and output
allocation. Jev favored removing ASCII origin mapping (0.40 versus
0.37 for no candidate). ASCII case folding preserves byte positions
and accent folding leaves these bytes intact. The implementation can
use identity offsets for all-ASCII input. Other input keeps the existing
whole-string Unicode folding and source mapping, including inputs
whose normalized and source byte lengths happen to match.

| Workload | B median | Candidate median goal |
| --- | ---: | ---: |
| ASCII token occurrences | 255.24 ns | ≤178.67 ns |
| Ranked phrase and prefix SQL with snippets | 115.52 µs | ≤121.30 µs guard |
| Computed score SQL | 222.67 µs | ≤233.80 µs guard |

Require five faster pairs out of six on the targeted kernel, a paired
median improvement of at least 5%, and an effect exceeding twice the
median absolute deviation. Repeat inconclusive or adverse timings at
fresh matched paths. Guard Unicode occurrences, Unicode snippets,
positioned analysis, the inherited tokenizer and both SQL queries
against a repeatable median or p95 slowdown above 5%. Preserve exact
token positions, source byte spans, stored analyzer keys, index and
result counts, memory observations, and zero fallback or cache hits.

The ASCII occurrence kernel reached 133.45 ns against 252.90 ns in the
paired B run. All six pairs improved and the paired median fell 47.22%.
On fresh executable paths it reached 136.42 ns against 257.91 ns.
The repeated SQL medians moved −0.83% for ranked retrieval and +0.43%
for the computed score. The same repeat recorded p95 changes of −1.06%
and +0.96%. Ranked retrieval still reads three posting blocks and
fetches eight rows from 32 candidates. The computed score still uses
one scalar seek over 32 rows. Peak query memory is 33,383 and 135,638
bytes respectively, with zero result-cache hits and zero fallbacks.

## Binder audit

The suite adds 20 isolated kernels, seven subsystem cases and two
embedded queries. Two inherited crate cases and two associated engine
controls bring the measured inventory to 33. The [binder report](evidence/binder-2026-12-19/README.md)
records the three source checkpoints, paired results and timing controls.

The original crate kernels time one `INT` and `BIGINT` common-type
selection and resolve 128 qualified references across two 64-field
namespaces. The alias workload performs 32 complete fixture invocations
per sample and checks exact physical names. Its ambiguity and miss
oracles run before timing. The engine's `sql_binder/128` binds already
parsed statements with three fields, a predicate, ordering and a
limit. Its fixture has no aliased relation, so it bypasses the changed
namespace lowering. `parameter_type_admission/128` checks already
declared wire OIDs. Those engine benchmarks provide surrounding
controls. The logical and physical plan variants belong to planning.

The only binder production delta from `3d764419` to `46ba6fa4` is in
`aliases::resolve_reference`. B reuses the extracted qualifier and
finds a field and its second match in a single iterator pass. The
original A checked duplicates before finding each match. Both must
preserve the exact error and original reference spelling, especially
for duplicate `_id`, shadowed and hidden fields, and names deferred
to the catalog. The comparator restores the original production code
and retains the current duplicate-identity regression.

| Behavior and owner | Callers | Tier 1 | Tier 2 | Tier 3 | Variations and oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Qualifier encoding and positional field maps, `aliases::{qualifier,ordered_fields}` | Engine alias admission, source namespaces, result-shape and execution lowering | Identifier encoding, positional prefix and overflow | — | Wide aliased cold read | Exact visible-to-physical pairs, declaration order, quoted case, unchanged row spelling and typed overflow | Measured | Subsystem rewrites consume prebuilt namespace maps. Identifier grammar and canonical SQL spelling are covered by the SQL crate |
| Qualified, bare and outer reference resolution, `aliases::{resolve_reference,resolve_reference_with_outer}` | Engine `aliases` projection, predicate and join lowering, nested-query scope | Narrow and wide lookups, first and late matches, miss, ambiguity, hidden, local and correlated paths | Inherited qualified batch, join and correlated rewrite | Cold indexed alias read and correlated query | Exact physical names, typed errors, duplicate reserved identity, passthrough spelling and local qualifier precedence | Measured | The engine discovers concrete sources and catalog-owned names. The crate decides the alias namespace behavior |
| Expression traversal and row expansion, `aliases/rewrite` | Aliased SELECT, JOIN ON, projection slots and nested statements | Leaf resolution above | Mixed and wide JOIN expressions, row comparison, correlated callback and rejection | Cold indexed alias read and correlated query | Complete rewritten AST, retained projection slots, ordered row fields, nested callback and error classification | Measured | Concrete nested source discovery, set and aggregate planning, and SQL evaluation use their own owners |
| CASE-like type policy and conditional carriers, `conditional` | Engine type inference, CASE, COALESCE, NULLIF, GREATEST, LEAST, set and join outputs, typed executor | Common numeric and character types, equal descriptors and invalid domains | Mixed CASE-like and COALESCE coercion | Correlated conditional projection and existing SQL suites | Null propagation, numeric widening, exact typed carriers, arity and incompatible type diagnostics | Measured | Full function and operator overload resolution, parameter constraints and run-time conversion are engine policy |
| Database and type scope, `BindingContext`, `catalog_scope`, `parser` | Session entitlements, stored view and projection reparse, catalog-scoped composite, domain and enum resolution | — | Scoped parsing with real catalog, prebuilt contexts and type shadowing | Existing stored definition suites | Ordered path, database selection, exact qualified type name and category, and refusal of a type outside the active database | Measured | The parser and attachment conversion have SQL-crate measurements. The embedded runtime catalog owns SQL session and stored-query orchestration |
| Persisted definition and CHECK admission, `definition_guard`, `check_comparison` | New and reloaded index, view, rollup, routine and CHECK definitions | Accepted and rejected parsed definitions and CHECK shapes | Published and legacy definition batch | Existing schema and constraint suites | Exact supported syntax, typed failure and original cast/operand metadata at the binder boundary | Measured | The guarded AST traversal lives in the SQL crate. Publication, storage and execution belong to their existing owners |
| CTE identity, physical collection identity and concrete AST attachments, `cte_identity`, `source_identity`, `ast` | Engine CTE resolution, physical source admission, typed planner and executor AST aliases | — | — | Correlated CTE and indexed alias SQL | One-component versus qualified identities, quoted labels, aliased source shape | Associated | Type aliases add no runtime work. Identity helpers delegate spelling or peel a source wrapper. Source discovery and CTE planning have separate owners |

### Binder optimization targets

Six alternating pairs measured reductions of 36.86% for wide qualified
lookups, 34.49% for wide bare lookups, 34.07% for the locally resolved
outer-aware path, and 14.39% for the inherited alias batch. The cold
wide alias and correlated SQL medians moved +0.68% and +0.54%. The
single-pass field resolution earns credit on the affected lookups.

The outer-local profile recorded 999 top frames in `resolve_field`,
1,124 in string comparison, and 228 in `ColumnIdentifierPath::parse_inner`.
The wide expression rewrite recorded 221 in the parser and 409 in
`resolve_field`, alongside allocation and copying. The outer-aware
wrapper already has the parsed identifier and qualifier before
delegating to the ordinary resolver, which parses the same string again.
Jev favored reusing that parsed identifier (0.57). Keep name spelling,
local precedence, and the separate outer lookup key. Preserve the
ordinary resolver's ambiguity, hidden-field, reserved-identity, and
catalog-deferral rules.

| Workload | B median | Candidate median goal |
| --- | ---: | ---: |
| Outer-aware resolution of local columns | 466.07 ns | ≤396.16 ns |
| Wide join expression rewrite | 20.43 µs | ≤17.37 µs |
| Cold wide-alias SQL | 513.83 µs | ≤539.52 µs guard |
| Cold correlated CTE SQL | 2.579 ms | ≤2.708 ms guard |

Require five faster pairs out of six for each claimed gain, a paired
median improvement of at least 5%, and an effect exceeding twice the
median absolute deviation. Repeat inconclusive or adverse timings at
fresh matched paths. Guard direct lookups, early outer returns, quoted
and shadowed inputs, and both embedded statements against a repeatable
median or p95 slowdown above 5%. Preserve exact rewritten names, typed
errors, compiler and seek counts, output rows and peak query memory.

The candidate reached 379.56 ns on the local outer-aware lookup and
15.49 µs on the wide rewrite. Paired medians fell 13.64% and 19.67%,
with six faster pairs each. Cold SQL medians moved +0.46% for the
wide alias and −0.53% for the correlated CTE. They kept one compile,
one index seek, eight inputs and results, and the same query-memory
peaks of 28,292 and 815,550 bytes. Three type-selection kernels were
about 1–2 ns slower in C. The report records the disassembly and
fresh-path controls, including +0.30% for whole-statement binding
and +4.15% for mixed conditional coercion.

## Maintenance audit

The suite adds 19 isolated kernels, 15 subsystem workloads and two
embedded SQL statements. The two inherited cases bring the total to
38. The report records paired measurements and the reasons for
rejecting the unit-dispatch trial. [Maintenance evidence](evidence/maintenance-2026-12-19/README.md)

The original schedule kernel exercises five dispatch states through
`due_window_preparation`. It never parses a retention duration. The
inherited window batch composes timestamp conversion, duration parsing,
cutoff subtraction, millisecond conversion, and completion. It is
the inherited benchmark on the changed production path.

The sole maintenance production change between `3d764419` and
`46ba6fa4` is in `retention/window.rs`. The original implementation
allocates a lowercase copy of the unit. The checkpoint trims one
ASCII plural suffix and compares units case-insensitively without
that allocation. The comparison restores only the original production
body and retains the current regression tests. Both implementations
must keep the same Unicode whitespace, integer parsing, checked
arithmetic, and diagnostic order.

Existing `tier5_scaling_lifecycle` cases exercise explicit retention
and full rollup refresh at 100k source rows. The projection rebuild
cases use 10k, 100k, and 250k source rows, and full verification and
repair each use 100k. These disk cases use their own source-row cadence.
They provide capacity coverage for lifecycle operations. The embedded
retention and incremental cases count completed SQL statements and
verify the work performed per statement.

| Behavior and owner | Callers | Tier 1 | Tier 2 | Tier 3 | Variations and oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Duration and cutoff conversion, `retention::window` | Policy enforcement, scheduled cutoff and progress | Valid, mixed-case and plural, Unicode whitespace, invalid amount and unit, overflow, timestamp conversion | Inherited window batch | Stationary explicit enforcement at a fixed UTC instant | Exact durations, cutoff, retained rows, skipped NULLs and error messages | Measured and optimized | CREATE validates the policy with separate SQL-side rules. Explicit enforcement reaches the maintenance parser on every invocation |
| Dispatch, pending windows, and policy state, `retention` | External DUE tick, explicit enforcement, committed and failed batch bookkeeping | Inherited schedule states and isolated failure progress | Small and batch-sized policy compositions | Explicit enforcement and existing scheduled/recovery integration tests | Early tick, resumable work, legacy duration, scoped ownership, cursor and timestamps | Measured | Scheduled deletion advances durable progress. The recovery suites exercise that changing state. The stationary timing requires the same scan on every invocation |
| Canonical aggregate and predicate SQL, `rollup_expression`, `rollups` | Bind, create, persist, reload, and match eligible rollup rewrites | Aggregate and predicate rendering, definition comparison, result type and order-column lookup | Existing definition and rewrite tests | Incremental-update fixture verifies a query using the published result | Quoted identifiers, escaped literals, supported shapes, deterministic definition and result columns | Measured | Engine binding and SQL rewrite own the full query setup. The rendering kernel isolates the crate's SQL construction |
| Incremental admission and affected groups, `rollups::incremental` | Mutation-triggered refresh and publication | Refresh eligibility and fallback reason | Small, capped, and overflow group decisions and aggregate admission | Incremental update on a known UTC-day group | Old and new keys, duplicates, nulls, negative time and eligible versus rejected changes. Existing unit tests cover the 64 KiB retained-key boundary | Measured | Engine owns native-index matching and publication generation. The maintenance crate owns the 256-group and retained-key byte limits |
| Aggregate state, result payload, and persisted identity, `rollups::{incremental,group_payload,row_identity}` | Per-group indexed refresh, rebuild and rollup output | Stable bucket and group identity | Small and larger mixed COUNT, SUM, MIN and MAX payloads | Incremental update with exact rollup result plus existing full-refresh capacity workload | Null inputs, order independence, integer overflow, JSON payload and exact identity | Measured | Disk refresh has a separate Tier 5 source-row cadence and retention configuration |
| Materialized projection schema, output, definitions, and index eligibility, `projections` | Generation build, update, index matching and reload | Projection metadata and identity decisions | Small and wide reference, schema and output batches | Existing materialized projection SQL and lifecycle suites | Traversal order, duplicate references, output relabeling, type and index admission, identity sensitivity to case and position | Measured | Publication and storage are engine-owned lifecycle operations. Existing integration suites verify their coupled result |
| Manifest admission, verification scope, and repair, `projections::{manifest,verification,repair_plan}` | Engine generation verification, administrative repair and output selection | Metadata decision fixture | Small and wide projection decision batches | Existing verification and repair suites plus full-verification capacity workload | Exact version, generation and collection checks, refusal paths, repair scope and consent | Measured | The crate validates metadata and plans bounded work. Reading storage, executing repair, and publishing generations use existing engine owners |

### Maintenance optimization targets

The six alternating A/B pairs put short duration parsing at 11.56 ns
and mixed-case parsing at 12.72 ns. B reduced their paired medians
by 37.50% and 34.01%. The inherited window batch reached 31.56 ns
per plan, down 18.85%. The fresh cutoff pairs put B at 30.79 ns,
down 20.69%. Explicit enforcement and incremental rollup moved
+0.06% and +0.93% at the median.

Five-second samples on B put 2,613 short-parser top frames and 817
window-batch top frames in Unicode whitespace splitting. The
`parse_duration` function itself accounted for 1,470 and 428 top
frames. Jev selected changing the already extracted unit (0.64).
Keep the whitespace and signed-number parser. Recognize the trailing
ASCII plural byte and dispatch by the remaining byte length before
one case-insensitive exact comparison. Probe UTF-8 unit boundaries,
repeated suffixes, and malformed input precedence.

| Workload | B median | Candidate median goal |
| --- | ---: | ---: |
| Short duration text | 11.56 ns | ≤10.64 ns |
| Mixed-case and plural duration text | 12.72 ns | ≤11.71 ns |
| Inherited window batch, per plan | 31.56 ns | ≤29.98 ns |
| Cutoff calculation | 30.79 ns | ≤29.25 ns |
| Explicit retention, 100k rows | 82.65 ms | ≤86.78 ms guard |
| Incremental rollup update, 100k rows | 568.77 µs | ≤597.20 µs guard |

Require at least five faster pairs out of six for a claimed gain,
a paired median reduction of at least 5%, and an effect greater
than twice the median absolute deviation. Guard the valid Unicode,
malformed, unknown-unit, overflow, composed policy and embedded
cases against repeatable median or p95 increases above 5%.
Preserve exact seconds, cutoff instants and messages, persisted
progress, scan and rollup work, and tracked query memory.

The unit-dispatch trial `fd7ef52d` missed these targets. Its paired
median moved +3.00% on short durations and +0.85% on the inherited
window batch. The 256-policy case moved +5.44%. The mixed-case
case improved in four pairs and its effect was within twice the
median absolute deviation. The benchmark commit keeps B's parser.

The window profile also recorded 236 top frames in `window::micros`.
B's compiled function calls signed 128-bit division to reduce Unix
nanoseconds to microseconds. A fresh six-pair control put B's
timestamp conversion at 14.404546 ns. Jev selected splitting whole
seconds and the subsecond contribution (0.86). Keep the checked
conversion at the end. For a pre-epoch instant, round its positive
subsecond term up before adding it to floor Unix seconds. That
preserves division toward zero across the epoch and second
boundaries, including sub-microsecond inputs.

The follow-up goals are at most 13.25 ns for timestamp conversion,
29.98 ns for window planning, and 29.25 ns for cutoff calculation.
The same paired acceptance rule and 5% guard apply to duration
grammar, composed policy and both embedded statements. The
regressions compare exact UTC microseconds and the previous
calculation at non-UTC offsets and the supported date bounds.

The retained change reached 12.70 ns for timestamp conversion,
28.79 ns per inherited plan, and 27.95 ns per cutoff. Paired
medians fell 16.30%, 5.71%, and 8.68%, respectively. The explicit
retention and incremental rollup statements moved +1.02% and
−0.09% at the median. Their p95 changes were +1.15% and +1.01%.
Both kept their exact SQL and lifecycle results. Retention scanned
100,000 rows, skipped two, and peaked at 3,227 accounted bytes.
Rollup recomputed one group and peaked at 9,008 or 9,013 bytes
according to the updated value, with both values verified on
all three builds.

The first paired retention run put both builds above the earlier
86.78 ms absolute guard. Six fresh pairs measured 80.28 ms on B
and 80.86 ms on the retained candidate, below that guard. Their
paired median moved +0.24% and p95 moved +0.46%. Fresh rollup
pairs moved −0.15% at the median and +0.08% at p95.

## Mutations audit

All 27 cases ran on the three comparison builds. The local evidence
includes baseline, candidate and focused control pairs, with exact
work and memory observations for both embedded upserts.
[Mutation benchmark evidence](evidence/mutations-2026-12-20/README.md)

The inherited microbenchmark classifies 65,536 conflicts per
invocation. The inherited batch builds 4,096 INSERT payloads per
sample with 32 invocations of 128 rows. Its three selected columns
all encode successfully. That case reaches the changed payload
builder. The conflict microbenchmark reaches the disposition
function and leaves EXCLUDED projection to its caller.

The historical production diff from `3d764419` to `46ba6fa4`
is confined to `insert_payload.rs`. Payload construction borrows
the field name before encoding and allocates the key only on
success. EXCLUDED construction uses the canonical stored spelling
directly, with the field treated as one delimited component. A
restores the original production file and retains the current
semantic regressions. Both implementations must preserve encoder
callback order, explicit JSON SQL NULL, first matching field type,
decode order, and the exact EXCLUDED keys.

Existing embedded evidence covers adjacent operations. The SQL
arms of `tier3_replay_durability` time INSERT batches followed by a
checkpoint UPDATE and COMMIT. The measurement includes write-mode
and replay behavior. The storage-mode measurement has a separate
reported-only UPDATE amplification probe. The accepted maintenance
fixture measures a keyed UPDATE with incremental rollup
publication. The two new upsert fixtures isolate the actual
conflict and EXCLUDED route in the engine on stationary tables.

| Behavior and owner | Callers | Tier 1 | Tier 2 | Tier 3 | Variations and oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| INSERT cells and payload, `insert_payload::build_insert_payload` | INSERT VALUES and SELECT engine adapters before default evaluation and constraints | Typed and unknown literals, DEFAULT, SQL NULL and failed encoding | Inherited three-field batch and mixed typed payload pipelines | Indexed upsert through normal INSERT | Exact JSON keys and values, omitted defaults, explicit JSON SQL NULL, callback ordering and failure propagation | Measured | Engine owns type coercion, evaluation, default lookup, memory admission and publication |
| EXCLUDED values and conflict state, `insert_payload::build_excluded_arguments`, `conflict` | INSERT conflict filter and assignment, duplicate target enforcement | Narrow and wide name maps, unsupported payload, insert/skip/update/refusal | Sparse and wide EXCLUDED pipeline | Indexed conflicting upsert with typed RETURNING | Exact keys for dots and quotes, absent-field SQL NULL, typed JSON and array values, first field match, one update per source target | Measured and optimized | Engine resolves index arbiters and the target row and owns statement staging. Separate atomicity and conflict suites exercise those contracts |
| Source width and generated identity admission, `insert_source`, `apply_identity_policy` | INSERT VALUES/SELECT shape checks and identity changes before defaults | — | Source width, identity rejection and multi-row projection | Existing INSERT SELECT and identity suites | First mismatched width, wildcard width, user and system overrides, output fields in source order and SQLSTATE 428C9 | Measured | Sequences and query execution are engine-owned. The crate owns which values reach them |
| Predicate classification and RETURNING types, `write::{equality,returning_types}` | Keyed UPDATE/DELETE candidate selection, staged composite equality, and array-aware RETURNING input preparation | Conjunction and equality extraction, exact and parsed field names | Wider predicate and output schemas | Existing keyed UPDATE and array RETURNING tests. New upserts verify adjacent typed results | Top-level AND order, OR and NULL refusal, reverse equality, exact name precedence, typed misses | Measured | The upsert fixture returns scalar and text values from proposals with a JSON field. The crate's RETURNING type helper attaches input metadata for schemas with array columns. Engine owns the final projected column types and row admission |
| Array update shape, `write::array_assignment` | UPDATE array elements and slices after binding | In-bounds advance, growth and refusal | Decode, grow and replace stored arrays | Existing UPDATE array suites | Nonstandard lower bounds, NULL gaps, JSON array element shape, source length and resource SQLSTATE | Measured | Core owns stored array codec and absolute dimension limits. Engine owns assignment expression evaluation and staged writes |
| Referential actions, row-wait witness capture, and truncate scope, `write::{referential_action,referential_row_wait,truncate}` | DELETE/UPDATE constraint handling, wait and recheck for shared publication, TRUNCATE dependencies | Stored action admission and default policy | Catalog-backed reverse witnesses and cyclic graph expansion | Existing cascade, staged DELETE/UPDATE, row-wait and TRUNCATE suites | Exact action, changed versus unchanged witness, reservation release, cycle and case deduplication, first missing reference | Measured | Engine owns parent lookups, locking, waits and Midge commit. The batch parent lookup in #1872 is separate engine/storage work |

### Mutations optimization targets

Six alternating A/B pairs reduced EXCLUDED construction by
24.45% for eight fields, 20.95% for 64 dense fields, and 26.07%
for 64 sparse fields. Early encoder failures improved 12.44%.
The dense composed payload fell 13.07% and the sparse composed
payload fell 21.91%. The first compact and wide upsert medians
moved +0.44% and −0.62%. Fresh upsert pairs retain the same exact
result and work contracts.

Five-second profiles on B found 110 top frames in hash-table
growth for the 64-field dense kernel, 161 for sparse, and 74 for
the composed dense rows. Field-name comparisons and canonicalization
also contribute. Jev selected pre-sizing the EXCLUDED result map
from the proposed object's field count (0.88). Each proposed map
key yields one distinct qualified result key. The caller already
charges those entries, and missing schema fields can add entries.
Keep the decoder order, first matching declared type, exact
stored-name spelling, and empty result for a non-object proposal.

| Workload | B median | Candidate median goal |
| --- | ---: | ---: |
| EXCLUDED, eight fields | 1.126 µs | ≤1.04 µs |
| EXCLUDED, 64 dense fields | 8.94 µs | ≤8.23 µs |
| Dense payload and EXCLUDED, per row | 31.59 µs | ≤30.01 µs |
| Compact indexed upsert | 376.68 µs | Paired median and p95 within the 5% regression guard |
| Wide indexed upsert | 1.403 ms | Paired median and p95 within the 5% regression guard |

Require at least five faster pairs out of six for a claimed gain,
a paired median reduction of at least 5%, and a change beyond
twice the median absolute deviation. Guard sparse EXCLUDED,
encoder diagnostics and unrelated mutation paths against a
repeatable median or p95 increase above 5%. Preserve exact
rows, lookup and publication counters, cache behavior and
tracked query memory.

### Mutations results

Pre-sizing the EXCLUDED map met all three local goals. Paired
medians fell 15.35% to 0.958 µs for eight fields, 15.36% to
7.461 µs for 64 dense fields, and 9.67% to 28.627 µs per
composed dense row. Each target improved in all six pairs. The
sparse shapes moved less than the 5% minimum gain threshold.

The 100,000-row compact and wide upserts stayed within the
regression guard. Their paired medians moved −0.72% and −1.49%,
and their p95s moved −0.37% and −0.89%. Each operation updated
and returned one source row with zero timed native scan entries,
zero result-cache hits, and unchanged tracked peaks of 8,927 and
53,532 bytes. Fresh six-pair controls kept the predicate, array,
identity and TRUNCATE measurements within the guard. The initial
12-table reference-proof p95 increase of 6.64% did not recur in
its focused repeat, which measured −3.26% at p95.
[Candidate pairs](evidence/mutations-2026-12-20/candidate.csv) · [Focused reference-proof pairs](evidence/mutations-2026-12-20/composed-controls.csv)

## Storage audit

The 36 benchmark cases ran on all three comparison builds. The report
records the matched historical and candidate measurements, work counts,
and regression controls.
[Storage benchmark evidence](evidence/storage-2026-12-20/README.md)

This pass holds published Midge 0.11.2 and previously accepted crates
fixed. The historical production diff changes the borrowed component
framing in key_codec.rs and the scaled float conversion in
column_batch_format_v1/alp.rs. A restores production code from
3d764419 in those two files and retains the current semantic tests.
B keeps the changes from 46ba6fa4.

The inherited targets cover twelve kernels and ten subsystem cases.
The new suite adds ten kernels, one native snapshot scenario and two
embedded ALP statements. The compact indexed upsert from the mutations
checkpoint supplies a third embedded control. The ALP fixture uses a
secondary column index on a heap table. The existing storage-mode
campaign covers primary column tables.

| Behavior and owner | Callers | Tier 1 | Tier 2 | Tier 3 | Variations and oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Key and prefix framing, key_codec and adapter::key_encoding | Row lookup, catalog and artifact addresses, native prefix bounds | Row-key round trip and empty, binary, ordered and multi-part framing | Prepared point lookup and native snapshot range | Indexed upsert and existing mixed-order scalar query | Flat published LexKey bytes, prefix termination and order | Measured | Namespaces and individual artifact families share the framing |
| Scalar keys, bounds and reservations, scalar_index and adapter::scalar_indexes | SQL equality and range probes, unique writes and expression indexes | Signed numeric and text key correctness | Bounded range/snapshot and prepared read/write | Upsert, binder index seek and mixed-direction scalar scan | Exact owner, native bounds, scan counts and SQL/reopened ordering | Measured and associated | Eligibility belongs to planner and binder |
| Heap codec, row_blob and adapter::storage_conversion | Row publication, materialization and projected reads | Small typed round trip and four sales kernels | Eight typed heap lane variants | Paired heap/column, typed primitive and replay read fixtures | Narrow, wide, nullable and text data, typed row equivalence | Associated | Per-field SQL coercion is covered in expressions and executor |
| Column codecs, column_batch_format_v1 | Secondary index builds and selected or typed reads | Integer, ALP and FSST chunks plus ALP scale, nullable decode and plain fallback | Existing paired automatic/plain column codec cases | 100k ALP creation/projection and primary column workloads | Exact float bits, NULLs, partial blocks, chosen codecs and work | Measured and optimized | Midge compression is native. Corruption and recovery retain their own tests |
| Point reads, snapshots, bounds and caches, adapter::transactions and streaming_scans | Pinned snapshots, typed pages, bounded document and index scans | Shared key and row kernels | Prepared reads, typed lanes and pinned native range | Ordered dashboard, replay read campaign and storage modes | Exact range order, held versus fresh values, typed read and memory evidence | Measured and associated | Native cache saturation is part of product capacity profiles |
| Write batches, overlays, sidecars and publication, adapter::documents and publication | INSERT/COPY, replay, derived index maintenance and atomic commits | Shared row, key and column kernels | Prepared transaction batch and snapshot visibility | ALP creation, upsert, replay durability and sustained projection writes | Exact source/returned row counts, stable generations and encoded bytes | Measured and associated | Native fault injection and concurrency scheduling stay in deterministic correctness tests |
| Retrieval sidecars and metadata, adapter::vector_indexes, fulltext_retrieval, time_series_indexes, graph_catalog_entries and cardinality_stats | Retrieval, ordered time-series scans, graph scans and statistics | Existing codec and retrieval kernels | Existing retrieval and catalog subsystems | Accepted search, vector, graph, time-series and maintenance workloads | Independent result and candidate checks, fallback and source generation | Associated | Algorithm, ranking and optimizer changes belong to their owning crates |
| Lifecycle, layout and recovery, adapter::core, databases, storage_compatibility and verification | Open or retire families, cleanup, reopen and recovery | — | Native storage lifecycle tests | Replay durability and existing recovery profiles | Real persisted layout, reopen and exact committed state | Associated | Restart, cloud, corruption and writer handoff require their own environments and tests |

Issues [#1862](https://github.com/cntryl/cassie/issues/1862),
[#1863](https://github.com/cntryl/cassie/issues/1863) and
[#1872](https://github.com/cntryl/cassie/issues/1872) cover separate
read, executor and write orchestration work. The published parent
lookup in [#1914](https://github.com/cntryl/cassie/pull/1914) stays fixed.

### Storage optimization targets

Across six alternating pairs, the borrowed key framing reduced
median latency by 14.93% to 44.13% across the four framing
shapes and 21.42% on the inherited row-key round trip. The
historical ALP changes reduced nullable encode latency by
12.96%, while full JSON decode rose 19.14% and selected JSON
decode rose 12.77%. Both codec regressions repeated in all six
pairs. The compact upsert and both embedded ALP statements
stayed within the 5% regression guard.

B's nullable ALP encode profile recorded 897 top frames in
Dragon decimal formatting, 132 in Grisu formatting and 858 in
bit packing. The scaled integer conversion and the JSON
materialization raised distinct performance questions. The
integer result must preserve decimal ties-to-even behavior,
signed 64-bit bounds, exact float reconstruction and the
earliest shortest persisted payload. Selected decoding must
validate the full ALP block payload and preserve the validity
bitmap's dense-to-physical ordinal mapping.

| Workload | Measured baseline | Candidate goal |
| --- | ---: | ---: |
| Exact-hundredths scaling | 66.828 ns | ≤50.121 ns |
| Nullable ALP chunk encode | 278.921 µs | ≤209.191 µs |
| Selected nullable ALP chunk decode | 5.948 µs | ≤3.866 µs |
| Indexed ALP projection | 9.604 ms | ≤8.164 ms |
| ALP index build | 705.448 ms | ≤634.903 ms |
| Full ALP JSON decode | 30.345 µs on A | ≤31.862 µs and paired median/p95 within 5% of A |

A claimed gain requires at least five faster pairs out of six, a
paired median reduction of at least 5%, and a change beyond
twice the median absolute deviation. The compact upsert,
typed decoding, plain fallback and unrelated controls keep a
5% paired median and p95 regression guard. Retain the pinned
Midge version, query resource contracts, native observations,
codec selection, encoded bytes and SQL result semantics.

The inherited heap-lane fixture opens a complete-source cursor
with the default lane cache. Its untimed complete scan populates
that cache for the timed repeats. The cases measure cached typed
pages and cursor setup. The row-codec kernels cover direct decode.
The existing typed primitive and paired storage campaigns attest
to the heap query paths.

### Storage results

The candidate met all six targets. Checked rounding reduced
exact-hundredths scale latency by 89.51% to 6.951 ns and
nullable ALP chunk encoding by 64.34% to 96.130 µs.
Selected nullable decoding fell 83.29% to 0.976 µs.
Full JSON decode used the shared numeric decoder and fell
8.75% to 26.820 µs in fresh pairs against the original build.

The embedded 100,000-row projection fell 29.14% to 6.741 ms.
Index creation fell 14.30% to 597.807 ms. The projection still
returned 400 rows without heap fallback, and each index build
published all 100 ALP score chunks. The native observations,
encoded byte counts and accounted query peaks matched. The
compact indexed upsert median moved +0.26% and its p95 +0.01%.
[Candidate pairs](evidence/storage-2026-12-20/candidate.csv) · [Original full decode comparison](evidence/storage-2026-12-20/full-decode.csv)

## Executor audit

The historical executor production change from `3d764419` to
`46ba6fa4` is confined to `Validity::from_flags`. It builds a word
at a time from borrowed Boolean lanes. A restores that original
implementation and retains the current regressions. B uses the
current implementation. Both retain the same earlier crate changes
and published Midge 0.11.2. The report includes all 24 scenarios and
the paired comparisons. [Executor measurement record](evidence/executor-2026-12-20/README.md)

The inherited microbenchmark packs 2,048 mixed flags 128 times per
iteration. The inherited subsystem folds a 256-position integer column
over 128 selected positions, with 85 valid values. It builds validity
outside the timed loop. The expanded suite times that construction
separately and inside representative folds, then follows nullable heap
lanes and skewed merge runs through embedded SQL.

| Behavior and owner | Callers | Tier 1 | Tier 2 | Tier 3 | Variations and oracle | Status | Exclusion |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Validity representation, validity | Native heap and column lane admission, typed dictionary and generic values | Inherited mixed bitmap, Boolean flag shapes, prepacked words and Value carriers | Integer pipeline builds the mask before visiting lanes | Nullable heap primitive rows. Existing column and indexed arms are distinct transport routes | Exact bitmap words, canonical homogeneous cases, tail validation, empty-carrier semantics | Optimized and verified | Heap produces Boolean flags. Authoritative column lanes can hand over packed words |
| Integer lane selection and arithmetic, IntegerLanes and aggregate::numeric | Typed SUM, COUNT and other lane consumers | Validity kernels above | Inherited selected sum and full pipeline with dense, null, gapped and duplicate positions | Primitive nullable heap SUM and COUNT. Existing typed group and aggregation campaigns | Logical callback order, physical validity, repeated positions, numeric promotion and first errors | Measured | SQL comparisons and cancellation policy belong to engine orchestration; the lane walk preserves its callback contract |
| Exact aggregate helpers, aggregate | Typed and scalar SUM, count, Boolean, interval, bitwise, statistics and regression operators | Existing numeric and typed kernels in upstream audits | NumericSum with real mask and typed visits | Existing analytics, typed primitive and expression aggregation queries | Empty groups, all NULL, wide result types, aggregate diagnostics and arithmetic behavior covered by owning suites | Associated | Group table building, SQL aggregate dispatch, cross-batch combination and operators live in the engine |
| Merge walk and join eligibility, join | Sorted merge, scalar subquery cardinality and EXISTS admission | Existing exact API tests for merge steps and bounds | Interleaved and skewed merge walks | Embedded skewed merge, existing five-relation planner query and relational SQL tests | End-exclusive runs, equal multiplicity and exact join output. Branch and row counts from real SQL | Optimized and verified | Sorting and retaining inputs and matches, vectorized joins, nested loops and side selection are engine-owned |
| Sorting and bounded ranking, ordering and retrieval | Engine sort-key construction, exact vector candidates, full-text and top-k retrieval | Existing value/type sort kernels. Rankings use production comparator | Bounded ranking and controlled NUMERIC sort keys plus existing engine projection/top-k | Dedicated vector and search checkpoints. Ordinary ordered SQL workloads | Ties, order, limits, exact priority, NUMERIC key scratch admission, refusal and release, and path counters | Measured and associated | The engine owns sorting, spill policy, query output, and cancellation. Midge owns storage |
| Row and batch lifecycle, batch and operator memory | Projection row lookup, joins, windows and collection of pull streams | Existing retained-size, lookup and accounted value kernels | Existing filter and projection operators | Embedded joins, runtime projection, windows and ordering | Alias lookup, row and batch bounds, reservation release, cancellation and documented memory peaks | Associated | Batch construction is a shared engine path. The core and runtime audits cover common accounting primitives |
| Typed transport capability and scan policy, typed_batch, typed_read_policy, scan and column_vector_eligibility | Column admission, selective reads, schema resolution, alias-sensitive fallback and explain | Existing type admission and signature probes | Existing heap and column scan cases plus new fold cases | Nullable heap, authoritative column and covering column fixtures, generated source and scalar-index seeks | Proven field mapping, safe fallback, compatible scalar conversion and exact descriptors | Associated | Capability functions are admission and diagnostic checks. Their caller paths provide system evidence |
| Sampling and small policy helpers, table_sample_policy and scan | TABLESAMPLE, sort order and schema-scoped character and enum access | Existing focused invariant tests | TABLESAMPLE/scan and execution policy integration | Existing sample and scan correctness coverage | Repeatable seed, bounds, method semantics, NULL/empty and order contracts | Covered by owning suites | Hash threshold and policy cost cannot be selected independently through SQL. Full I/O and materialization sit outside these helpers |

The reference Tier 2 engine owners already exercise a composed filter,
projection and top-k at 2,000 rows. The embedded nullable heap benchmark
supplies typed transport and aggregate receipts for row_true and
row_not_false. Its existing preflight runs against the timed fixture,
so plans and lanes may already be warm. The separate embedded executor fixture verifies merge
strategy and exact matched rows with 8,192 lower distinct keys and a
512-row duplicate run at the match key. Its timed engine is fresh from
seeding. Issues [#1674](https://github.com/cntryl/cassie/issues/1674),
[#1602](https://github.com/cntryl/cassie/issues/1602),
[#1862](https://github.com/cntryl/cassie/issues/1862) and
[#1863](https://github.com/cntryl/cassie/issues/1863) concern separate
feature or orchestration scopes.

### Executor optimization targets

Six alternating comparisons show the historical word-at-a-time
change reduced the inherited 2,048-flag benchmark by 82.51%.
The three-flag case increased 17.17% in the same comparisons.
The two nullable heap aggregates improved by 6.22% and 5.28%.
The skewed merge fixture gives a separate baseline for the
unchanged merge walk. Its 8,192 lower distinct keys repeatedly
encounter one stationary run of 512 equal keys.

The sparse bitmap profile put 3,462 samples in the collection
loop that assembles words. The skewed merge profile put 3,789
samples in the measured merge closure with the run walk inlined.
Source and independent probes confirm that eight Boolean lanes
can be gathered in their existing bit order, and that a merge
step needs run boundaries only for the side or sides it advances.

| Workload | Measured baseline | Candidate median goal |
| --- | ---: | ---: |
| Mixed bitmap, 2,048 flags | 364.837 ns | ≤255.386 ns |
| Sparse bitmap, 2,048 flags | 391.714 ns | ≤274.200 ns |
| Three mixed flags versus original | 9.640 ns | ≤10.122 ns |
| Skewed merge walk, 2,048 input rows | 273.094 µs | ≤27.309 µs |
| Embedded skewed merge | 168.284 ms | ≤156.504 ms |

Claim a gain only with at least five faster pairs out of six,
a paired median reduction of at least 5% and a reduction beyond
twice the median absolute deviation. Check both median and p95
for the three-flag case against A. Use a 5% regression guard
against B for homogeneous flags, balanced merge, the typed heap
queries and unrelated controls. Preserve raw validity words,
nullable results, operator paths, exact counts and memory limits.

### Executor results

Packing eight Boolean lanes at a time reduced the mixed 2,048-flag
case from 365.379 ns to 42.946 ns and the sparse case from 394.243 ns
to 69.273 ns. The three-flag case beat the original implementation
by 15.51% in paired median and 15.43% in paired p95. The skewed merge
walk fell from 274.182 µs to 1.200 µs by avoiding repeated reads of
the stationary run. The embedded join reached 162.224 ms with a
4.09% paired median reduction. It missed the 156.504 ms goal. The
same 100,512 candidates produced 512 rows through merge execution
with no runtime fallback.
