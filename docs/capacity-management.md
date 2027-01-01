# Capacity Management

Cassie capacity management is an operator feedback loop for single-node read-model deployments.
It helps decide when to reshape projections, add or remove indexes, move tenants to another independent node, schedule rebuild work, or collect stronger benchmark evidence.

This is a documented baseline, not a production SLA or capacity-based admission-control system.
Cassie reports the size of its stored files through `/metrics.capacity`, and the exact logical key/value bytes through `GET /metrics/capacity`.
The first reads no stored rows. The second reads every key and value, so request it when you need it and do not poll it.
Use these reports together with host disk measurements for `CASSIE_STORAGE_PATH`, EXPLAIN diagnostics, catalog views, and benchmark scenarios.
Deployment-profile evidence is advisory until a production owner records targets and thresholds for that profile.
Pgwire and REST have transport-level connection caps, and SQL execution has a local query-worker
cap through `CASSIE_MAX_QUERY_WORKERS`. Exhausted query permits return SQLSTATE `53300` and are
released on completion or error. A statement that waits for a row or unique key of another
transaction gives its worker up for the wait, so more statements can be open than workers exist.
Pgwire connections and the shared query-memory budget bound them. A REST document write that
waits for a row gives up its REST worker in the same way. Such a statement or request keeps its
blocking thread, so the server allows as many threads as its limits admit work: the sum of
`CASSIE_PGWIRE_MAX_CONNECTIONS`, `CASSIE_REST_MAX_BLOCKING_WORKERS`, and
`CASSIE_MAX_PASSWORD_AUTH_WORKERS`, plus 32 for the server itself (360 by default). It reads these
settings when it starts and creates a thread only when work needs one. Raising the connection limit
therefore also raises the number of threads that many waiting statements can occupy. These local
caps do not replace capacity planning, tenant movement, or workload-specific benchmark thresholds.

## Signal Sources

| Source | Use |
| --- | --- |
| `GET /metrics` or `Cassie::metrics()` | Runtime, query, storage-family operation counts, cache occupancy, fallback counters, projection work, retention, rollup, time-series, search, vector, hybrid, pgwire, REST signals, and file bytes per family and database. |
| `GET /metrics/capacity` | Exact entries and logical key/value bytes by family, database and category. It reads all stored data and stops at the query timeout, or after 30 seconds at the latest. |
| `EXPLAIN` and `EXPLAIN ANALYZE` | Access path, fallback reason, storage mode, selected index, rollup rewrite, time-series bucket diagnostics, projection freshness, and candidate strategy. |
| `pg_catalog.pg_operational_assignments` | Local tenant, partition, node, and projection assignment metadata for external routers. |
| `pg_catalog.pg_projection_operations` | Projection version, freshness, checkpoint, lag, rebuild, verification, and last-error state. |
| `pg_catalog.pg_table_storage` | Effective table storage mode: row-store, column-indexed, or column-store. |
| `pg_catalog.pg_projection_integrity_reports` and `pg_catalog.pg_projection_repair_reports` | Verification and repair pressure after rebuilds or divergence checks. |
| `pg_catalog.pg_maintenance_debt` | Persisted derived-state retry pressure, target generations, redacted errors, and fallback reasons for rollup and other maintenance artifacts. |
| [Performance Contracts](performance-contracts.md) | Tier 5 manual 10k/100k/250k scaling scenarios, deployment-profile ids, and the evidence labels that tie workloads to metrics. |

## Capacity Dimensions

| Dimension | Watch | Operator action |
| --- | --- | --- |
| CPU | Rising `query.latency_ms_total / query.count`, high `pgwire.blocking_elapsed_ms_total` or `rest.blocking_elapsed_ms_total`, growing search/vector/hybrid candidate counts, join/aggregate row counters, and repeated parallel fallback counters. | Add or reshape indexes, materialize projection-specific read shapes, use rollups/column batches for analytical paths, reduce candidate fan-out, or move hot tenants/projections to another independent node. |
| Memory | `memory.process.anonymous_bytes`, `memory.storage.budget.used_bytes / memory.storage.budget.limit_bytes`, `runtime.running_queries`, `runtime.query_admission_permits / runtime.query_admission_rejections`, `plan_cache.entries / plan_cache.max_entries`, `feedback.entries / feedback.max_entries`, query-cache miss rates, candidate counts, vectorized join batch size, and row-blob fallback counts. | Tune `CASSIE_MAX_QUERY_WORKERS` with memory headroom, bound result sets, reduce candidate budgets, split hot read models, or replace broad interactive scans with projection-shaped reads. |
| Disk and storage IO | Host size and free space for `CASSIE_STORAGE_PATH`, `/metrics.capacity` file bytes per family and database, `GET /metrics/capacity` category byte totals, `storage.schema.reads`, `storage.data.reads`, `storage.temp.reads`, corresponding storage writes, storage errors, projection row/index write counters, retention deletes/skips, and column-batch compressed/uncompressed byte totals. | Keep free-space headroom for snapshots and rebuild targets, remove unused indexes, enforce retention deliberately, schedule compaction or host-level cleanup according to Midge guidance, and move tenants before free space or write IO becomes the limiting resource. |
| Index overhead | `projections.write_index_puts`, `projections.write_index_deletes`, `read_paths.index_seek_scans`, `read_paths.prefix_scans`, `read_paths.range_scans`, `covering_indexes.row_fetches_avoided`, covering-index fallbacks, vector fallback reasons, and column-batch bytes. | Keep indexes that serve documented read-model paths, remove indexes that add write cost without read usage, prefer composite/covering indexes for hot pages, and treat vector/column-batch structures as capacity-bearing sidecars. |
| Projection count and rebuild pressure | Projection catalog rows, `projections.materialized_builds`, `projections.materialized_refreshes`, `projections.write_rebuild_target_puts`, `projections.version_swaps`, `projections.stale_marks`, verification counters, and mixed-execution fallbacks. | Cap concurrent rebuild work externally, run rebuilds outside hot serving windows, keep inactive rebuild targets within disk headroom, verify before swap, and split heavy projection families across independent Cassie nodes. |
| Tenant and partition load | `pg_catalog.pg_operational_assignments`, router-side per-tenant QPS/latency, hot collection names in read-path diagnostics, pgwire active sessions, and REST/pgwire route or protocol counters. | Route tenants to the node that owns their local assignment, mark assignments draining before traffic movement, add independent nodes for isolated hot tenants, and keep Cassie out of cross-node query routing. |
| Cache occupancy | `plan_cache.entries`, `plan_cache.max_entries`, plan-cache hits/misses/evictions, `feedback.entries`, `feedback.max_entries`, query-cache hits/misses, schema-epoch rejects, and deserialize rejects. | Increase documented cache limits only when memory headroom exists, reduce query-shape churn, prefer prepared/parameterized access patterns through pgwire clients, and watch invalidations after schema or index churn. |
| Fallback rate | `fallback_reason` in EXPLAIN, `read_paths.degraded_offset_scans`, column-batch fallback counters, rollup stale fallbacks, time-series fallback scans, vector/hybrid prefilter fallback counts, join fallbacks, and projection mixed-execution fallbacks. | Treat repeated fallback as capacity debt: add the missing index or projection shape, refresh stale rollups/projections, fix unsupported predicates, or document the degraded path as intentionally batch/offline. |

## Advisory Thresholds

These thresholds are starting points for manual operations and local development feedback.
Tune them per deployment profile before using them as alerts.
The current `local-dev-fallback-10k` and `local-dev-fallback-100k` profiles provide repeatable developer feedback, not capacity-admission or SLA evidence. The 250k fixture class is reserved for manual Tier 5 scale evidence and carries the same limitation.
Local benchmark runs cover projection refresh, graph setup, time-series scans, HTTP document create/get, mixed ingest/query, and HTTP vector search. Treat those observations as environment-labelled comparisons, not as production thresholds; the canonical evidence rules live in [Performance Contracts](performance-contracts.md).

### Profile threshold matrix

The current matrix makes the operational interpretation explicit without promoting a service
objective from source-only evidence. The disk, cache, and fallback values below are advisory
starting points; the remaining objective fields stay pending until a retained complete run
provides the required measurements.

| Deployment profile | Disk headroom alert | Cache alert | Fallback alert | Admission / cancel / recovery / saturation objective |
| --- | --- | --- | --- | --- |
| `local-dev-fallback-10k` | 30% normal, 50% before snapshot or rebuild | 90% sustained occupancy or frequent evictions | Any repeated expected-path fallback | Diagnostic only; do not promote |
| `local-dev-fallback-100k` | 30% normal, 50% before snapshot or rebuild | 90% sustained occupancy or frequent evictions | Any repeated expected-path fallback | Diagnostic only; do not promote |
| `local-dev-fallback-250k` | 30% normal, 50% before snapshot or rebuild | 90% sustained occupancy or frequent evictions | Any repeated expected-path fallback | Diagnostic only; do not promote |
| `workstation-apple-m5-arm64-apfs` | Same advisory headroom rule; record physical disk usage | Same advisory cache rule; record host memory | Reproduce, explain, and retain per-path counters | Pending complete same-commit benchmark, soak, recovery, and failure-injection evidence |
| `native-linux-amd64-disk` | Same advisory headroom rule; record mounted-volume usage | Same advisory cache rule; record host memory | Reproduce, explain, and retain per-path counters | Pending representative native-Linux evidence and owner approval |

Required measurements for the pending objective column are: admission rejection rate and
latency, cancellation acknowledgement latency, backup/restore duration, rebuild/repair
duration, disk growth, and sustained mixed-workload saturation at the declared fixture and
client/worker axes. Until those artifacts are retained with matching commit, toolchain, fixture,
and profile identity, alerts are operator guidance rather than SLA or release gates.

A bundle is comparable only when its samples are distinct runs (unique `run_id`), none are
`shape_only`, every manifest uses `cassie-operational-evidence.v2`, and their fixture, lockfile
checksum, exact Rust compiler/Cargo identity, normalized secret-free runtime configuration,
image digest, platform, and host core count, memory, and filesystem all match. Historical v1
manifests remain valid diagnostic records but cannot support thresholds. Reported variance is the
sample standard deviation, so a proposed bound is never derived from a spread that the population
estimator would have understated.

### Value classification

Every value in this document falls into exactly one of three categories; treating one as another
misrepresents its support level:

| Category | Meaning | Example | Enforcement |
| --- | --- | --- | --- |
| Advisory alert | Manual-operations starting point; not validated against repeated runs. | The disk headroom/cache/fallback values in the profile threshold matrix above. | None; tune per deployment before using as an alert. |
| Planned release gate | An exact-digest CI check should block merge/release on a missing or failing artifact, independently of the underlying number's SLA status. The workflow described by PR #226 is absent from the current workflow tree and GitHub workflow registry, so this is not an active CI gate. | The manifest validator remains a reviewable contract; there is no current operational-readiness workflow run for this release candidate. | `validate_operational_evidence_manifest` and its tests remain available; no current workflow invokes the validator. |
| Supported production objective | A numeric bound backed by a retained, same-profile, multi-sample bundle with recorded variance. | None currently exist for any profile in the matrix above (`Pending`/`Diagnostic only`). | `validate_threshold_evidence_bundle` defines the comparability contract a bundle must satisfy. Unlike the release-gate row above, no workflow runs it against retained artifacts yet, so it is a reviewable contract rather than an active gate. |

| Signal | Advisory threshold | Response |
| --- | --- | --- |
| Disk free space under `CASSIE_STORAGE_PATH` | Below 30% during normal serving, or below 50% before snapshots, restore tests, large index builds, or projection rebuilds. | Add capacity, move tenants, reduce retention horizon, or defer rebuild/snapshot work. |
| Plan or feedback cache occupancy | Above 90% for sustained traffic, or frequent evictions with rising query latency. | Raise cache limits if memory allows, normalize query shapes, or reduce schema/index churn. |
| Row-blob or degraded fallback rate | Any repeated fallback on an interactive read-model path that is expected to use an index, rollup, time-series path, column batch, or projection. | Use EXPLAIN to identify the reason, add the required access path, or move the workload to an offline/reporting profile. |
| Rebuild target writes | Rebuild write counters rising while interactive latency also rises. | Isolate rebuild windows, reduce concurrent rebuilds, or move serving traffic to another node before rebuild. |
| Retention work | Large `retention.deleted_rows` or `retention.skipped_rows` spikes near hot serving windows. | Run retention explicitly during maintenance windows and verify dependent rollups/projections after enforcement. |
| Search/vector/hybrid candidates | Candidate totals grow faster than result totals or p95/p99 benchmark results regress at the same fixture scale. | Tighten structured prefilters, tune vector index options, materialize a narrower projection, or split retrieval workloads. |
| Pgwire/REST blocking elapsed time | Blocking elapsed totals rise faster than request/query counts. | Check slow SQL, auth/provider paths, client concurrency, and whether expensive admin work is sharing the serving node. |

## External Capacity Movement

Capacity movement is external orchestration over independent Cassie nodes.
Cassie exposes the local assignment view and local metrics, but it does not move tenants, rebalance partitions, copy projection data, or route queries.

Use [Operational Scale](operational-scale.md) as the assignment lifecycle contract:

1. Identify the overloaded scope from router-side tenant/projection metrics, Cassie latency and fallback metrics, EXPLAIN diagnostics, host resource usage, and `pg_catalog.pg_operational_assignments`.
2. Prepare a target independent node with the required projection data and access paths.
3. Claim the target assignment with a higher generation.
4. Move new router traffic externally.
5. Mark the source assignment `draining`, wait for router-side in-flight work to finish, then mark it `released`.
6. Keep rollback simple by claiming a known-good node with a newer generation if target validation fails.

Use targeted movement before broad fleet changes.
Move a tenant when one tenant dominates query latency or candidate counts.
Move a projection when rebuild, verification, rollup, search, vector, or analytical work for that projection pressures the serving node.
Move before disk pressure blocks snapshots, restores, index builds, projection rebuilds, or Midge maintenance.

## Sizing Workflow

1. Start from the query shapes in [Performance Contracts](performance-contracts.md), not from generic database benchmarks.
2. Choose the closest deployment profile, usually `local-dev-fallback-10k` for fast feedback or `local-dev-fallback-100k` for heavier local evidence; use the 250k fixture class only for manual Tier 5 scale work.
3. Run the matching manual cntryl-stress scenarios for the feature family you are changing and keep the profile id in the report line.
4. Capture `/metrics`, `families` and `categories` from `GET /metrics/capacity`, representative `EXPLAIN ANALYZE` output, host CPU, memory, and `CASSIE_STORAGE_PATH` disk usage before and after the change.
5. Compare fallback counters, cache occupancy, candidate counts, storage-family operations, advisory capacity bytes, and rebuild/write-amplification counters against earlier evidence for the same profile.
6. Decide whether to add an access path, reshape the projection, move a tenant/projection to another independent node, or keep the workload as explicit batch/offline work.

## Threshold Evidence Bundle Rules

Proposing a profile-specific threshold requires a *bundle* of comparable retained manifests, not
a single run. `validate_threshold_evidence_bundle` in
`tests/support/operational_evidence.rs` enforces this deterministically before any value is
derived from a bundle:

- Fewer samples than the declared minimum: rejected. A single measurement can never satisfy a
  `min_samples > 1` requirement, so it can never be promoted to an SLA by this function alone.
- Any sample failing the single-manifest shape contract (incomplete, malformed, wrong revision,
  wrong platform/profile pairing): the whole bundle is rejected, with the offending sample index
  and field named in the error.
- Any sample pinned to a commit other than the bundle's expected commit (mixed-revision): rejected.
- Any sample whose `deployment_profile` does not match the bundle's declared profile (outside the
  declared profile): rejected.
- Any v1 sample, missing v2 toolchain or runtime configuration field, or disagreement in those
  identities: rejected. The runtime identity contains only allowlisted, nonsecret settings:
  local storage mode and path kind, private-hop REST transport, query timeout, disabled embeddings,
  release benchmark profile, and configured soak duration. The password itself is never retained.

A bundle that passes returns per-metric sample count, mean, and standard deviation for every
`elapsed_ns` field, satisfying "record sample count and observed variance" without asserting that
the resulting numbers are themselves a production objective. See `threshold_evidence_bundle` in
`tests/bench_operations.rs` for the deterministic coverage.

## Production Evidence Backlog Checklist

Close the remaining production evidence blockers by recording evidence, not by changing runtime
behavior in this guide. The checklist is a backlog for future validation work and is not production deployment qualification.

- larger fixture runs: execute the relevant benchmark owners against the next declared fixture
  scale, record p50/p95/p99, throughput, fallback counters, capacity bytes, host CPU/memory/disk
  state, and the exact commit and command line.
- capacity thresholds: define profile-specific alert values for disk headroom, cache occupancy,
  candidate growth, fallback rate, rebuild/write pressure, and blocking elapsed time before using
  advisory thresholds as production alerts.
- deployment-profile notes: record host shape, storage mode, data shape, workload mix, fixture
  scale, `CASSIE_STORAGE_PATH`, runtime threshold overrides, rollback/fallback evidence, and the
  owner allowed to compare future runs against the profile.
- Non-goals for this backlog: do not implement capacity-based admission control, automatic disk movement,
  replication, disk rebalancing, quorum reads, or production deployment qualification as part of evidence
  closure.

## Current Limits

- Cassie does not perform automatic tenant movement, capacity-based admission control, distributed routing, replication, quorum reads, or cross-node repair.
- Pgwire and REST enforce local connection admission caps through `CASSIE_PGWIRE_MAX_CONNECTIONS` and `CASSIE_REST_MAX_CONNECTIONS`; over-capacity pgwire connections receive SQLSTATE `53300`, and over-capacity REST connections receive HTTP `503`.
- `/metrics.capacity` reports `file_bytes` and `files` by Midge family and for each database. Files are compressed, can hold superseded row versions, and do not hold writes that wait for a flush. Memory storage has no files, so it reports 0.
- `GET /metrics/capacity` reports advisory logical key/value bytes by Midge family and by major Cassie category: row blobs, scalar indexes, full-text metadata, vector sidecars, column batches, projection metadata, temporary artifacts, and other data.
- Capacity bytes are local to one Cassie data directory and are not a physical disk-usage, compaction, replication, movement, or admission-control contract.
- Capacity guidance is advisory until a deployment profile records benchmark targets, host profile, data shape, workload mix, and operator thresholds.
