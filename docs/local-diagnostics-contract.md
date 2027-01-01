# Local Diagnostics Contract

This document defines Cassie's local health, readiness, metrics, capacity, and operational
metadata fields. It is an operator and integration contract for one single-node Cassie process;
it is not a fleet, routing, placement, failover, or replication API.

## HTTP Health

The unauthenticated endpoints are intentionally small and contain no user data:

| Endpoint | Fields | Meaning |
| --- | --- | --- |
| `GET /healthz`, `/readyz`, `/startupz` | `status`, `ready`, `collections`, `version` | Kubernetes-style startup/readiness probes over local startup state. `status` is `ok` when `ready` is true and `starting` otherwise. |
| `GET /livez` | `ready` | Kubernetes-style liveness probe: the process is answering requests. It does not assert storage readiness. |

`/health` and `/liveness` remain compatibility aliases for existing clients.
Readiness-backed probes return HTTP `200` when `ready` is true and HTTP `503` while startup is incomplete.

Health fields are stable snake-case JSON names. `collections` is a count, not a collection-name
list, and health responses never include credentials, query text, row values, or tenant payloads.
The routes are suitable for local process and restart smoke checks; they do not establish a
production availability objective.

### Selected storage recovery admission (#819)

The v0.2 transaction work selects an instance-level recovery-required latch after an
unconfirmed native publication. This contract is pending the combined transaction gate;
the selected behavior must not be described as qualified before that gate completes.

Health responses use the registered in-memory SQL/REST catalog count and never open a
native storage read. `collections` is cached metadata, not a durability or freshness proof;
low-level mutations outside the supported catalog publication paths may require hydration
before the count reflects them.

After the latch, `GET /health` preserves its compatibility HTTP 200 response with
`ready: false` and `status: "recovery_required"`. `GET /healthz`, `/readyz`, and `/startupz`
return HTTP 503 with that same readiness body. The process-only `/liveness`, `/livez`, and
`/targetz` aliases keep HTTP 200 and `ready: true`. These seven exact canonical GET paths remain
available without storage access. The existing canonicalizer still removes trailing slashes. Other methods or canonical paths, static UI, authentication,
and `/metrics` receive the existing terminal storage diagnostic (SQLSTATE 58030 / HTTP 503).
The metrics endpoint has no quarantine authentication exception: its current token and
capacity paths access native storage.

Ordinary REST admission checks precede authentication, repeat after request-body waits,
and run inside the actual blocking worker before its operation. Publication waits use that
request's cancellation handle and absolute deadline. A recovery-required response states
that the earlier operation's outcome is uncertain and this new operation was not submitted;
recover the engine and reconcile the earlier outcome before retrying work.

#### Operator guidance while storage is fenced

The latch is cleared only by reopening the store, which means restarting the Cassie
process; nothing in a running instance clears it. Until then every read, write and `BEGIN`
returns `58030` without being submitted, and `ROLLBACK` is accepted. Midge never retries an
unknown commit and cannot cancel an admitted one, so Cassie does not either.

1. Stop sending traffic and do not retry the statement that returned `58030`. Its
   transaction ended on that session and its effect is unknown, not failed.
2. Restart the process. Midge recovery makes the interrupted transaction present in full
   or absent in full; there is no partial state.
3. Reconcile through data the transaction itself wrote. A projector that writes its
   checkpoint in the same transaction reads the checkpoint after restart: if it advanced,
   the commit applied; if not, replay from the retained source. Do not infer the outcome
   from the error, from a timeout, or from replica or cache state.
   After a hard kill of a local-storage process, Midge keeps the dead writer's lease
   until it expires (30 seconds plus 15 for clock differences), so an immediate restart
   waits for it, logging `Waiting for the writer lease`, before it opens the listeners.
   Embedded constructors do not wait and return `Writer lease held`. If the kill landed during a lease
   renewal, a `.midge_leader.lock` file can remain in the data directory and Midge
   refuses to remove it itself. Confirm that no Cassie process is using that directory,
   remove the file by hand, then restart. Observed once in 15 kill-and-reopen runs with a
   2 second test lease; the frequency at the default lease is not measured.
4. Writes are accepted again once the store reopens. A client pool may reuse its
   connections, because the failed transaction left each session idle.

## REST SQL deadlines

An expired REST request deadline returns HTTP `408`. An independent SQL
deadline that expires first returns HTTP `504`.

Once SQL succeeds, Cassie stops applying the REST request timer to result
construction, including reports from `EXPLAIN ANALYZE` statements that
commit writes. Independent SQL deadlines and explicit cancellation still apply
while Cassie builds the response.

## Observed source reads

`EXPLAIN ANALYZE` keeps the planned access path and the existing diagnostic
fields. Its structured `analyze.source_read` and corresponding
`observed_source_*` text fields describe the statement's observed cursor
work. They report a collection scan, an index-named heap read, or mixed paths,
as well as the storage mode and row count. For the covered document cursor the
count is the visible rows returned to the executor before its residual filter.
A typed lane page includes visible rows examined by a cached lane filter.
The count includes a named candidate once the cursor returns its visible row.

An exhausted cursor with no rows reports zero. When the statement has no
covered source observations, these fields are absent. The initial coverage
comes from the controlled SQL row cursor and its document and typed lane
consumers.

`analyze.typed_aggregate` reports attempts, declines and completions for the
single-table ungrouped typed aggregate path. An attempt enters typed selection,
a decline passes control back to ordinary execution, and completion means
the aggregate produced its result, including for an empty input. The
statement's workers share these
observations within one execution. Plain `EXPLAIN` only describes the plan.

For single-collection plans with `GROUP BY`, `analyze.typed_grouped_aggregate`
reports the same three counts separately. The text fields use the prefix
`typed_grouped_aggregate_`. An attempt begins after the initial eligibility
and routine checks. A grouped fold that returns no groups still completes.
A selection that yields to ordinary execution declines. An error during typed
selection or folding records only the attempt. Plans excluded before selection
omit this observation. Grouped star joins retain their own success counters.

The optional `analyze.typed_work` reports measured aggregate operator work
for the statement. `batches` and `input_rows` count batches and rows delivered
to aggregate WHERE, `selected_rows` counts the rows passed to the fold, and
`output_rows` counts the rows produced by completed typed aggregates. A
cached lane filter can reduce delivered rows before WHERE. Transport counts
distinguish heap lanes, document conversions, authoritative columns, encoded
segments and finished-input replay. They include all typed inputs delivered
during the statement, including other typed consumers. A completed empty
aggregate reports zero input batches. A declined selection reports its reason
in `typed_decline_reason`, with mixed reasons identified separately. A typed
attempt that failed before completing a batch has no measured batch counts.
Aggregate FILTER clauses do not count as a second WHERE.

## Metrics

`GET /metrics` requires the normal authenticated admin boundary. `Cassie::metrics()` returns the
same object for embedded operators. The top-level fields include:

| Field | Meaning |
| --- | --- |
| `uptime_seconds` | Local process uptime. |
| `running_queries` | Statements that run now, including those that wait for another transaction and hold no query worker meanwhile. |
| `ready` | Current local startup state. |
| `runtime` and `query` | Admission, cancellation, latency, and query outcome counters. |
| `plan_cache`, `query_cache`, `execution_result_cache`, `feedback` | Cache occupancy, limits, and hit/miss or invalidation counters where applicable. |
| `storage` and `capacity` | Storage-family operations and advisory local logical byte usage. |
| `cardinality` | Planner statistics reads, writes, rebuilds and unavailable hints, along with submitted, coalesced, retried, refused and published COPY refreshes. |
| `column_batches`, `projections`, `rollups`, `retention`, `read_paths` | Derived-state maintenance, rebuild, refresh, fallback, and selected read-path counters. |
| `rest` and `pgwire` | Local transport request/session and blocking-boundary counters. |

Metrics are aggregate diagnostics. Query text, credentials, row values, embedding payloads, and
raw tenant data are not emitted. Unknown fields may be added; existing field names retain their
meaning and JSON type.

## OpenTelemetry collection

Cassie's server binary can export request traces and selected runtime metrics
to an OpenTelemetry Collector over OTLP gRPC. Export is disabled by default.
Set these variables on the Cassie task to enable it with a local Collector
sidecar.

```sh
OTEL_ENABLED=true
OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4317
CASSIE_OTEL_SAMPLE_RATIO=0.1
```

Set `CASSIE_OTEL_SLOW_STATEMENT_MS` to a positive integer to observe slow
Simple Query statements and extended Execute. The threshold is inclusive.
The duration begins before worker admission and includes statement output and
the implicit completion held by the statement, where applicable. The same
elapsed value feeds `cassie.pgwire.observed_statement.duration` and the
threshold decision. `cassie.pgwire.slow_statements` counts crossings
independently of trace sampling. Sampled statements receive a
`cassie.query.slow` event. Unsampled statements with a valid trace context
receive a single independently sampled `cassie.pgwire.slow_statement` root
linked to the original context. The original trace retains its sampling
decision. Both paths omit SQL, parameters, object names and row values. When
a fitted Simple Query or fresh, unpaged Execute reports observed source work,
both the event and the linked root include the source, returned-row, memory
and applicable typed aggregate attributes
listed below. Both carry `db.system.name`, the available operation,
`cassie.query.duration_ms` and the SQLSTATE when the statement reports one.
On fitted SELECTs, `cassie.query.bind_ms` covers parameter preparation,
`cassie.query.plan_ms` covers statement plan resolution including lookup,
and `cassie.query.execution_ms` covers the bound result call. These intervals
are inside the worker. A prepared Execute does not inherit frontend Parse
or Bind message time. `cassie.query.parse_ms` measures the Simple Query
worker's admitted parse. Earlier preflight parsing remains outside the
statement interval. Unobserved phases are omitted.

When slow observation is enabled, `cassie.query.worker_ms` measures the
successful admitted SQL call on its worker for fitted output. This includes
any binding, planning and execution inside that call. `cassie.query.commit_ms` measures an implicit
commit on the Simple Query worker or the deferred implicit commit this
statement owns. The attributes appear only for measured work. They accompany
the sampled statement and its slow event or the independently sampled root.
The terminal write child remains the response boundary.

The root links to the unsampled server statement's context. Slow observation
is disabled when the variable is absent. The bounded exporter can drop spans
under pressure.

`OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` and
`OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` override the shared endpoint for their
respective signals when set.
Supply an HTTP or HTTPS gRPC origin without a path. The Collector must enable
its OTLP gRPC receiver. Use HTTPS for remote or authenticated collectors.
Cassie validates HTTPS using the task image's system trust roots. Keep HTTP
inside a trusted private network, for example a Collector sidecar on localhost.
If the collector requires authentication, supply
`OTEL_EXPORTER_OTLP_TRACES_HEADERS` or `OTEL_EXPORTER_OTLP_HEADERS` from the
deployment's secret configuration. Keep header values out of logs and task
definition source. [OpenTelemetry Collector configuration](https://opentelemetry.io/docs/collector/configuration/)

For metrics authentication, use `OTEL_EXPORTER_OTLP_METRICS_HEADERS` or the
shared `OTEL_EXPORTER_OTLP_HEADERS`.

Sampling defaults to 1 and accepts ratios from 0 through 1. The sampler is
parent-based: a caller's sampled or unsampled decision wins, and the ratio
applies only to spans without a parent. REST spans include the HTTP method and
response status only. Pgwire spans report simple statements, including `COPY`,
`BACKUP` and `RESTORE`, and prepared execution using fixed span names and error
status. Each statement span carries `db.system.name` (`cassie`) and
`db.operation.name`, a keyword from a closed set such as `SELECT`, `UPDATE`,
`CREATE TABLE` or `COMMIT`. It never carries object names or SQL text. An
Execute of an empty statement or a missing portal omits the operation. When a
Simple Query statement or an extended Execute selects a pgwire ErrorResponse
within its existing span, `db.response.status_code` contains the ErrorResponse
SQLSTATE. Successful statements omit this attribute. Trace attributes omit
error messages, SQL text, SQL parameters, HTTP URLs and headers, credentials,
peer addresses, table and role names, and row data. Existing tracing events stay
in local logs. The exporter works asynchronously, drops spans when its bounded
queue fills, and gives buffered spans up to three seconds to flush at shutdown.
A missing or unreachable collector leaves the database available.

At startup the server logs one line with the export state and the reason. If an
OTLP endpoint is set while export is disabled, it also logs a warning that names
`OTEL_ENABLED`.

### Storage spans

The storage engine's spans are exported with the server's own:
`midge.commit`, `midge.flush`, `midge.compaction`, `midge.recovery`,
`midge.checkpoint`, `midge.write.stall` and `midge.cloud.upload`. Set
`CASSIE_OTEL_STORAGE_SPANS=false` to leave them out. Their attributes are
limited to numeric sizes and identifiers, a durability or object kind, a stall
reason and an error type. Storage events are not exported or logged.

A commit is a child of the statement that ran it. When an implicit transaction
commits after its statement, at the end of a Simple Query or at Sync, the last
statement's span stays open until the commit finishes and parents it. A commit
that serves several statements sits under the last of them, or under `COMMIT`
for an explicit transaction, and that span links to the others, up to 128.

Flushes and compactions start their own traces and link to the commit that
triggered them. Cloud uploads start their own traces too. The published engine
does not yet link an upload to the statement that wrote the data
([cntryl/midge#1278](https://github.com/cntryl/midge/issues/1278)), so an upload
that finishes after a response cannot be reached from that statement's trace.
Storage work that no statement caused, such as the periodic operator feedback
write, has no parent. Startup recovery runs under its own
`cassie.startup_recovery` root. Index publication has no background task: it
runs inside `CREATE INDEX` or is replayed during startup recovery, and its
commits appear under that span.

A standalone pgwire Simple Query can join a caller's trace. Put one canonical
W3C version `00` parent comment immediately before the statement:

```sql
/*traceparent='00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01'*/ SELECT 1;
```

Leading ASCII whitespace is allowed. The comment uses lowercase hexadecimal
with nonzero trace and parent span IDs. Missing, malformed, misplaced or
multiple leading comments leave the statement independently traced. Batches
of multiple statements do not consume the comment. `COPY`, `BEGIN`, `COMMIT`
and `ROLLBACK` accept it like any other standalone statement. The server's statement span
uses the caller's trace ID and parent span ID within the existing sampling policy.
Cassie does not retain the context for later requests or export the comment as an
attribute.

When a sampled Simple Query or fresh, unpaged Execute sends fitted SELECT
rows, the statement span includes observations from any covered source cursor.
`cassie.query.source_path`, `cassie.query.source_storage` and
`cassie.query.source_rows` use the same boundaries as EXPLAIN ANALYZE.
`db.response.returned_rows` counts the rows sent to the client.
`cassie.query.memory_peak_bytes` and `cassie.query.memory_budget_bytes`
describe that execution's admitted memory. For an attempted single-table
typed selection the same summary adds `cassie.query.typed_aggregate_`
or `cassie.query.typed_grouped_aggregate_` with `attempts`, `declines`
and `completions` suffixes, using the EXPLAIN ANALYZE boundaries. These
describe actual aggregate selections. The summary omits unavailable fields.
The optional typed-work fields report input, selected and output rows and
the observed batch counts by carrier. Streamed pages, suspended portals and
spill output have no inferred work counts.

For Simple Query and prepared Execute SELECTs, `db.query.summary` on the
sampled statement contains the operation. Setting `CASSIE_OTEL_TABLE_NAMES=true`
adds the single plain collection name from a direct SELECT. Names are
disabled by default. Aliases, delimited names, expressions and compound
sources do not contribute names. The summary never includes SQL, literals,
parameters or row data. Slow SELECT events and linked roots carry the operation-only summary.
Slow events, linked roots and metrics omit names.

The locked Midge adapter lacks the retained commit-context link needed for
late cloud uploads. The server installs the enabled OTLP meter provider before
opening Midge. The published engine then registers its `cntryl-midge` instruments
on the host meter. The server keeps runtime callbacks weak and registers them
only after a successful open. Embedded clients retain control of their provider.

Cassie advertises `cassie_traceparent=1` in a startup `ParameterStatus` message
for clients that can send a per-execution parent with the extended protocol.
Send any ordinary Parse first. Immediately before the intended Bind, send a
Parse with statement name `_cassie.traceparent`, zero parameter type OIDs and
SQL consisting of one canonical version `00` `traceparent` comment. The marker
returns the standard `ParseComplete` without changing the prepared statement
registry or the transaction. The following Bind uses the original statement
name and supplies its parameters as usual. The comment can occupy at most
73 bytes. Invalid W3C values within that envelope do not attach a parent. An
oversized marker, invalid marker shape or nonzero parameter OIDs return a
protocol error without echoing the input.

An accepted Bind attaches the parent to its own portal execution. Each Execute
through the terminal response uses that parent, including a suspended portal
resumed within the same explicit transaction after Sync. A later Execute of a
completed portal gets an independent span. A different frame, an error or a
Sync discards a pending marker. Sync also drops the parent of an accepted Bind
whose first Execute has yet to run. Failure, cancellation, portal replacement,
portal close and rollback retire the attached context. Cassie leaves SQL text,
parameter values and the carrier out of the export.

The `pgwire.response.write` child span covers the write of an already encoded
statement terminal frame to the response writer. It covers `CommandComplete`
for Simple Query and Execute, plus `PortalSuspended` and `EmptyQueryResponse`
for Execute. The span uses the existing statement trace and reports an error
status on a failed write. The child omits statement or response data. Earlier
data rows, error-response handling, later buffer flushes, connection-level
Flush and Sync, and `ReadyForQuery` are outside this phase.

Use the platform log pipeline to collect container output or route logs to a
Collector with an appropriate log receiver. `GET /metrics` continues to return
authenticated JSON.

The OTLP metrics reader collects the following instruments every 60 seconds.
The original runtime points have no attributes. Native points use only
the published engine's bounded dimensions. The additional gauges read
bounded snapshots and omit unavailable measurements.

Traces and metrics share one resource:

| Attribute | Value |
| --- | --- |
| `service.name` | `cassie` |
| `service.version` | The package version, followed by `+<revision>` when the build passed `CASSIE_BUILD_REVISION` |
| `service.instance.id` | A random UUID for each server process |
| `deployment.environment.name` | Absent unless configured |

`OTEL_RESOURCE_ATTRIBUTES` can set `service.version`, `service.instance.id` and
`deployment.environment.name`. Cassie ignores every other key in it. The
container image takes the revision as a build argument:

```sh
docker build --build-arg CASSIE_BUILD_REVISION="$(git rev-parse HEAD)" .
```

| Metric | Kind | Source |
| --- | --- | --- |
| `cassie.pgwire.active_sessions` | Gauge | Active admitted pgwire connection handlers, including startup and authentication |
| `cassie.query.active` | Gauge | Current running queries |
| `cassie.query.accounted_memory` | Gauge | Bytes in the runtime's current query memory observation |
| `cassie.query.admission_rejections` | Cumulative counter | Query-worker admission rejections |
| `cassie.query.memory_budget_rejections` | Cumulative counter | Terminal typed memory refusals at the covered heap decode boundary |
| `cassie.pgwire.observed_statement.duration` | Histogram (ms) | Elapsed duration for statements observed with the slow threshold enabled, including those below it |
| `cassie.pgwire.slow_statements` | Cumulative counter | Completed observations meeting or exceeding the configured threshold |
| `cassie.pgwire.transaction_rollbacks` | Cumulative counter | Active pgwire transactions retired by rollback |
| `cassie.storage.wal_pending_writes` | Gauge | Native pending WAL writes |
| `cassie.storage.hybrid_bytes` | Gauge | Hybrid storage capacity, committed and free bytes, distinguished by `state` |
| `cassie.pgwire.statement.duration` | Histogram (ms) | Observed statement duration by operation and observed source path |

The native meter reports commit, read, flush, compaction, WAL sync, write
stall and cloud upload duration in seconds. It also exports WAL bytes and
backpressure waits, flush bytes, compaction debt, rewritten bytes and
failures, read probes, block-cache requests, write stalls, transaction
conflicts, per-pool memory usage and limits, pending cloud uploads and cloud
bytes. Native write stalls and conflicts use their own reason and kind.
The published meter has no native abort series. The pgwire rollback counter
observes actual transaction retirement. It excludes statement forks, savepoints,
idle rollback and commits. Hybrid storage capacity
is available only when the engine reports a local hybrid storage budget.
The statement histogram uses the same elapsed interval as the existing slow
observation metric. It omits an unobserved path.

The memory-refusal counter initially covers reservations to decode heap rows
for plain unordered Simple Query reads of a resolved base heap table. It
increments only if the typed refusal reaches the statement's terminal outcome.
Client errors retain SQLSTATE `54000` and the existing error message. Metrics
export uses a bounded gRPC timeout, and the
SDK's metrics reader waits at most five seconds for shutdown. An unavailable
collector does not prevent the database from serving requests.

Readiness probes can use `/readyz` without converting metrics. Client-side
tracing can measure calls to Cassie independently of server-side spans.

## Capacity And Maintenance

`metrics.capacity` reports `file_bytes` and `files`, in total and under `families` for `schema`,
`data`, `temp`, `default`, `other` and each `database:<name>`. `data` is the sum of the databases.
It comes from the file list of Midge and reads no stored rows. Files are compressed, can hold
superseded row versions, and do not hold writes that wait for a flush. Memory storage has no files
and reports 0. `supported` is `false`, with the reason in `errors`, when the sizes cannot be read.

`GET /metrics/capacity` reports advisory logical key/value bytes in stable `families` and
`categories` objects, with `supported`, `entries`, `key_bytes`, `value_bytes` and `total_bytes`. It
needs the same administrator login as `/metrics`. It reads every key and value, so its cost grows
with the data. It uses a REST worker, and stops at `CASSIE_QUERY_TIMEOUT_MS`, when the client
disconnects, and after the 30 seconds of any REST request at the latest. A store that takes longer
to read has no exact report over REST; use the file sizes, or `pg_database_size` over pgwire. Before this route existed, `metrics.capacity` held this report.

None of these values are a compaction state, admission control, or cross-node capacity.

Projection freshness, rebuild, verification, and repair pressure are queryable through the
documented `pg_catalog.pg_projection_operations`, `pg_catalog.pg_projection_integrity_reports`,
`pg_catalog.pg_projection_repair_reports`, and `pg_catalog.pg_maintenance_debt` views. Failed or
stale derived state must remain observable while query execution uses the authoritative fallback.

## Operational Assignments

`pg_catalog.pg_operational_assignments` is the queryable local assignment record. Its stable
fields are `assignment_id`, `node_id`, `projection_id`, `tenant`, `partition_key`, `generation`,
`state`, `routing_hint`, and `updated_ms`. `state` is one of `claimed`, `draining`, `released`,
or `failed`. Assignment metadata is persisted and hydrated on restart.

The view is metadata only. Cassie performs no routing, placement, movement, failover,
replication, fleet coordination, or remote repair. External orchestration owns those workflows;
see [Operational Scale](operational-scale.md).

## Operator Actions By State

Each supported diagnostic state has one deterministic operator reaction. States not listed here
have no defined operator action and must not be inferred as safe to ignore.

| Surface | State | Meaning | Operator action |
| --- | --- | --- | --- |
| `/healthz`, `/readyz`, `/startupz` | `ready = false` | Startup has not finished. | Wait and re-poll; do not route traffic. Escalate if `ready` stays false past the expected startup window for the deployment profile. |
| `/livez` | `ready = false` | Process is not answering. | Restart the process; escalate if repeated restarts do not recover liveness. |
| `pg_catalog.pg_operational_assignments` | `claimed` | This node owns the assignment at the recorded generation. | Normal state; no action. Confirm `generation` is the highest known value before trusting the claim. |
| `pg_catalog.pg_operational_assignments` | `draining` | External orchestration is moving traffic off this assignment. | Stop routing new work externally; wait for in-flight work to finish, then mark `released`. Do not delete data while draining. |
| `pg_catalog.pg_operational_assignments` | `released` | This node no longer owns the assignment. | Safe to reclaim local resources for the assignment. Rollback: re-claim with a higher generation if validation on the new target failed. |
| `pg_catalog.pg_operational_assignments` | `failed` | The last claim/drain/release transition did not complete cleanly. | Manual intervention required: compare `generation`/`updated_ms` against the intended target, then re-issue a claim with a higher generation. Do not retry automatically. |
| `pg_catalog.pg_maintenance_debt` | Non-zero debt rising | Derived state (projection/rollup/index) is falling behind its source. | Run the documented rebuild/repair workflow during a maintenance window; escalate if debt keeps growing after rebuild. |
| `pg_catalog.pg_projection_integrity_reports` | Verification failure | A projection's derived rows disagree with the authoritative source. | Query continues to serve from the authoritative fallback. Run repair; treat repeated failures on the same projection as an escalation, not a routine retry. |
| `pg_catalog.pg_projection_repair_reports` | Repair failure | An attempted repair did not converge. | Do not retry automatically. Escalate for manual investigation; keep serving from the authoritative fallback in the meantime. |
| `/metrics.capacity` or `GET /metrics/capacity` | Advisory threshold breached | See [Capacity Management](capacity-management.md) signal table. | Follow the matching response in that table; these are advisory, not release gates. |

These reactions describe local operator behavior only. Claiming, draining, releasing, or
retrying a remote node's assignment is external orchestration and is not part of this contract.

## Evidence Boundary

The `rest_metrics`, `metrics_capacity`, `metrics_runtime`, `operational_smoke`, and
`operational_ownership` modules in `tests/rest.rs`, `tests/metrics.rs`,
`tests/bench_operations.rs`, and `tests/storage_indexes.rs` provide local request,
capacity, runtime, restart, and assignment evidence. These tests establish field shape and local
behavior only. Production thresholds, sustained capacity, and availability claims require
retained deployment-profile evidence as described in [Capacity Management](capacity-management.md)
and [Production Readiness](production-readiness.md).

Retained operational manifests fail closed unless they identify the exact revision, deployment
profile, platform, and host resource context: CPU model, online core count, total memory,
filesystem type, and evidence-volume total and available bytes. That context supports comparison
between repeated same-profile runs; one runner snapshot is not itself a latency, throughput,
capacity, or availability commitment.

## Pgwire statement failure events

Set `CASSIE_PGWIRE_LOG_STATEMENT_FAILURES=1` to emit local warning events for
Simple Query preflight and execution failures and extended Parse, Bind,
Describe, and Execute dispatch failures. The setting defaults to off. The
process emits up to 64 events per one-second rate window across all connections.
Each event records SQLSTATE, elapsed microseconds, protocol operation, phase,
and the authenticated pgwire backend PID when available. Validated trace
carriers also provide a trace ID when present at the observed boundary.

The optional fingerprint groups coarse SELECT and EXPLAIN SELECT shapes.
It uses bounded parsed structure and excludes identifier strings, literal
values, and bind values. It is omitted for unsupported or unavailable
shapes, including failed Parse requests with no accepted syntax tree.
Fingerprints are build-local diagnostics. The event omits SQL, parameters,
rows, credentials, and the client error text. Client responses and metric
labels keep their existing contracts.
