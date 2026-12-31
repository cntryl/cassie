# Production Readiness

This document owns deployment evidence, measured operating limits and remaining
operational work. [Feature Support](feature-support.md) records concrete
behavior, implementation gaps and exclusions. Passing tests supplies evidence
for those cases and does not establish an unmeasured operating envelope.

## Project posture

Cassie is a pre-release project. The unreleased 0.1.0 baseline and every
capability share that posture; APIs, client behavior and persistent formats may
change according to the documented release and format contracts.

Local disk-backed smoke evidence catches correctness and gross resource-bound
regressions. It does not establish production latency, capacity, cancellation
latency, recovery time or sustained concurrency at an unmeasured scale.

## Product release boundary

The [Product Roadmap](product-roadmap.md) defines the product sequence from
[100.000] - Foundational work: projection store through [300.000] - Production readiness and evidence.
The v1.0.0 milestone is the product outcome for named deployment profiles,
security and identity operations, observability, bounded resources, recovery,
and workload-specific deployment evidence. This document records the supporting
evidence and limits without expanding SQL or server compatibility scope.

PostgreSQL 19.0 comparisons qualify selected behaviors named by current
roadmap milestones and issue criteria. The former complete-core-SQL/full-PLpgSQL
program (#791–#793) was closed as superseded. Neither that program nor the size
of its retained test corpus is a production-readiness gate. Qualification is
owned by the active [[300.000] - Production readiness and evidence milestone](https://github.com/cntryl/cassie/milestone/23), the [release checklist](release-checklist.md), and the production evidence below. GitHub milestones remain tied to finite product outcomes in the roadmap.

The [v0.5.0 release qualification record](v0.5-release-qualification.md) tracks the authoritative-columnar feature gate separately from deployment measurements and operational evidence. Its pending checks are not production evidence.

## Graph qualification snapshot — 2026-11-16

The [v0.6 graph qualification record](graph-v060-qualification.md) retains the
complete locked-suite result, later affected tests, strict workspace Clippy,
format and touched-test checks by exact source identity. Native typed paths and
arrays passed through `tokio-postgres` and the explicit public Psycopg workflow.
All 20 graph benchmark scenario rows passed correctness, including 100k weighted
routes under a 64 MiB query budget and the nine topology points; several
release-profile timing rows failed quality. The committed raw artifacts retain
those failures. This finite milestone evidence remains scoped to the recorded
graph workloads and supplies no native production-capacity or release-publication
evidence.

## Prior Local Check Snapshot — 2026-10-29

This candidate-tree result predates the 2026-10-30 0.1.0 format reset. It does
not qualify the current baseline; repeat the ordered gate on the exact release
commit.

On 2026-10-29 the ordered local gate passed on the documentation scope
worktree `audit/v03-mvp-scope-20261029`, based on main
`3eb621c640cd1df0e95a43819fd4735c013659dd`:

- `cargo build --locked --bin cassie`: passed.
- `cargo test --locked`: 9,844 passed, 0 failed, 12 ignored across 35 targets.
- Strict workspace/all-target/all-feature pedantic Clippy: passed.
- `cargo fmt --all -- --check`: passed.
- No Rust test files were changed by this documentation scope slice.
- `cntryl-tools validate-docs`: passed for 126 Markdown documents.

This is local working-tree evidence, not validation on a frozen release
commit. Selected client workflows and exact-release-commit browser, benchmark,
and disk-backed operational evidence still need resolution. GitHub Actions are
disabled, so hosted checks and publication are unavailable.

The earlier [Local Development Readiness checkpoint](local-development-readiness.md)
records the same test count on a candidate working tree based on `75dd9269`,
without an exact run-tree SHA. PR #1115 subsequently merged its composite-index
restart test to main at `3eb621c640cd1df0e95a43819fd4735c013659dd`; its hosted
check rollup was empty while Actions were disabled.

### Historical main snapshot — 2026-10-19

The earlier local gate ran on `main` at base commit
`39523c963b744e375070c749ecb56a3897845c9e` with an uncommitted documentation
and test-fixture-label reconciliation. No runtime source changed.

- `cargo build --locked --bin cassie`: passed.
- `cargo test --locked`: failed in `tests/catalog_security.rs` with 279 passed
  and 123 failed. A focused reproduction of
  `type_catalog_discovery::should_advertise_pgcrypto_in_available_extension_catalog`
  confirms `pg_catalog.pg_available_extensions` is absent. This is planned
  #843 behavior. The remaining failures span backend/session statistics,
  server-control helpers, catalog shapes and size/visibility functions, and type
  discovery; they have not been individually mapped to source findings or issue
  owners. Do not attribute them to #843 based on this run alone.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic`:
  passed.
- `cargo fmt --all -- --check`: passed.
- `cntryl-tools validate-tests -f tests/sql_queries/types/uuid_lsn/uuid_hash_lsn.rs`:
  passed (36/36).

## Historical Workflow and Branch-Protection Snapshot — 2026-10-30

GitHub readback on 2026-10-30 reports repository Actions permission `enabled: true`; CodeQL is
active, while `Containers`, `Version`, `CI Backend`, `CI Frontend`, and `Publish` are manually
disabled. No `Operational readiness` workflow is present in the current workflow tree or registry.
At that snapshot, `AGENTS.md` prohibited enabling or dispatching workflows; no
backend, benchmark or release workflow was dispatched for that record.

PR #1144 remains open at `92bf7c77babd5c24c08fdf7dafb861d8b0eb3fba`. CodeQL run
`41117159326` completed successfully on this exact head: all four language analyzers and the
umbrella check passed. The head includes the type-only diagnostic and regression for alert 522
(`rust/cleartext-logging`); an open-alert query scoped to `refs/pull/1144/head` returned no alerts.
The only recorded review is a GitHub Advanced Security bot comment; no human review or review
decision is recorded. This analysis does not establish backend test or release qualification.

The 2026-10-30 `main` branch-protection readback returned no applicable repository rules and the
branch-protection endpoint returned 404 (`Branch not protected`). There is no active `main` branch
protection. These observations should be reviewed before selecting a repository-wide protection
policy; no ruleset or protection setting was changed.

Historical coverage recorded on 2026-10-12 is retained as context only: backend
CI filtered out `ui/**`, frontend CI ran for frontend-related paths, and PRs
[#940](https://github.com/cntryl/cassie/pull/940) and
[#941](https://github.com/cntryl/cassie/pull/941) had successful backend checks.
Those path filters and results do not describe current hosted coverage or
active branch protection.

## Evidence Present

- The repository's locked build, full-test, pedantic Clippy, formatting, and
  touched-test validation gates are defined. The latest local worktree result is
  recorded in [Testing and Validation](testing/validation.md); it is not an
  exact-release-commit qualification.
- Integration coverage across SQL, indexes, transactions, pgwire, REST, search, vector, analytics, projection lifecycle, and recovery adapters.
- The documented named-client catalog subset is limited to the documented columns of
  `information_schema.tables` and `information_schema.columns`, with lifecycle tests plus retained
  passing sqlx 0.8.3 and Diesel 2.2.6 loopback pgwire manifests. Other virtual catalogs
  retain their documented coverage and exclusions; PostgreSQL-internal parity is not claimed.
- The implemented limited-procedure subset is confined to one persisted Cassie SQL statement with
  positional argument binding. Restart, deterministic unsupported-syntax, recursion,
  transaction-control, and `tokio-postgres` create/call/read evidence are retained; PL/pgSQL,
  triggers, dynamic SQL, and business-procedure workflows remain outside the product contract.
- Restart and generation-fencing coverage for multiple persisted derived artifacts.
- Tiered benchmark owners with environment-labelled local observations.
- Persisted full-text SQL evidence covering posting reads, exact BM25 equivalence, snippets, structured prefilters, bounded candidate row fetches, transaction overlays, corruption fallback, cancellation, and memory limits.
- Exact, HNSW, IVFFlat, and hybrid evidence covering bound parameters, persisted candidates, exact reranking, structured filters, deletion visibility, explicit fallback diagnostics, cancellation, hard memory limits, and at least 0.90 ANN recall on deterministic 10k and 100k disk-backed fixtures.
- The [HNSW Release Evidence](hnsw-release-evidence.md) contract fixes the representative fixture,
  graph parameters, exact-top-k recall comparison, resource observations, and interrupted-publication
  recovery proof. Its exact-head native-Linux artifact link remains open until the release-candidate
  run completes; selected query behavior does not establish Cassie-wide capacity.
- The [IVFFlat Release Evidence](ivfflat-release-evidence.md) contract fixes the representative
  list, probe, training, filter, recall, resource, and interrupted-publication matrix. Its exact-head
  native-Linux artifact link remains open until the release-candidate run completes.
- Deterministic local-server contracts for OpenAI, OpenAI-compatible, TEI, Ollama, Voyage, Cohere, and local embeddings, including request shape, ordering, dimensions, retry deadlines, transport timeouts, and active cancellation.
- Remote embedding-provider evidence is mock-provider evidence: it covers authentication headers,
  HTTP 429 handling, bounded retry attempts, query-deadline clamping, response limits, and
  deterministic failures. It does not establish hosted availability, provider quotas, model
  availability, service latency, or account-specific authorization. Operators must monitor the
  selected service and size retry counts and query deadlines to its published rate-limit policy.
- Security-boundary coverage for constant-cost authentication failures, bounded login state, atomic REST session quotas, explicit external HTTPS attributes, bounded provider responses, streaming transport deadlines, parser complexity budgets, and live database-access revocation.
- Health, metrics, EXPLAIN, projection diagnostics, capacity guidance, snapshot/restore guidance, and repair runbooks.
- Retained container and supply-chain evidence for supported targets from
  earlier runs. The 2026-10-30 local ARM64 image and restart smoke is recorded in
  [Testing and Validation](testing/validation.md); its digest is local-only and it
  does not satisfy exact-release-commit or amd64 evidence. No backend, benchmark,
  or release workflow had been dispatched under that snapshot's no-dispatch
  instruction; those historical results were unavailable.
- Named evidence boundaries are defined in [Deployment Profiles](deployment-profiles.md); the
  native-Linux profile remains an explicit evidence requirement rather than an implied claim.
- The release support, upgrade, rollback, and security-response envelope is defined in
  [Support, Release, and Security-Response Policy](support-policy.md).
- Bounded pull execution, portal streaming, cancellation, result-cache isolation and invalidation, compact row layout, specialized access paths, and shared worker-permit coverage.
- The [Query Qualification Evidence](query-promotion-evidence.md) inventory maps each optimized query
  family to an independent baseline and retained evidence. Seeded differential cases cover scalar
  pagination and overlays, mapped-graph reads against the independent oracle, join and CTE rewrites, window ties
  and null ordering, and insertion-order permutations. These close #11's named evidence gaps; each family retains its
  documented limitations and remaining feature-owner and operational evidence requirements.
- The selected opt-in adaptive surface is limited to feedback-informed scalar read selection and
  vectorized-to-merge inner/left equi-join switching. A retained backend-CI artifact records a same-commit
  `cassie-adaptive-profile-<commit>` artifact with fixed/evaluation results, plans, storage reads,
  candidates, memory, workers, fallback diagnostics, and configuration. Deterministic tests cover
  feedback guards and failure states plus restart rollback. Other adaptive paths remain outside this selected scope, and the default
  profile remains disabled.
- Fixed-duration time-series indexing is implemented for positive integer minute, hour, and day widths.
  The 15-minute, 1-hour, and 1-day differential matrix is backed by independent authoritative-row
  controls, and PR [#231](https://github.com/cntryl/cassie/pull/231) records the exact qualification
  commit and retained native-linux-amd64-disk artifact `cassie-benchmark-issue-27-time-series-pr231`.
  Rollups, retention workflows, calendar buckets, local-time boundaries, and daylight-saving
  semantics remain outside this selected surface.
- The local materialized projection lifecycle is implemented as defined in
  [Materialized Projection Lifecycle](materialized-projection-lifecycle.md). PR
  [#233](https://github.com/cntryl/cassie/pull/233) records exact commit
  `815e962b3edaa2fe4cf1edb48fc2040b4aee0492` with retained native-linux-amd64-disk Tier 5
  artifacts for `perf.rebuild.refresh.100k` (run 35087618539), `perf.verification.full.100k`
  (run 35092899983), `perf.repair.projection_hashes.100k` (run 35092902383), and
  `perf.replay.lag_catchup.100k` (runs 35092897748 and 35095312063). Every measured sample
  completed all logical operations with zero failures, timeouts, drops, duplicates, validation
  errors, fallbacks, or worker leaks, and peak accounted query memory stayed within the 64 MiB
  budget. Refresh, verification, and repair throughput met acceptable or authoritative gate
  quality; replay throughput was noisy on hosted runners and is diagnostic only, not a replay
  latency or capacity objective. Column-store table mode, retained 250k capacity rows, and
  deployment-profile alert thresholds remain outside this evidence. [Production evidence ledger](https://github.com/cntryl/cassie/issues/849)
- Canonical v1 column-batch format and corruption tests, automatic typed codecs, selected-value dictionary and FSST decoding, encoded scan and filtered-aggregate parity, generation-fenced range copy-on-write DML, and paired Tier 2 codec acceptance gates. ALP codec version 1 has the retained `should_emit_cross_architecture_stable_alp_bytes` golden fixture, sparse-null and exact-result fallback/rebuild coverage, unknown-version fail-closed coverage, and paired `perf.column.alp_selective_scan.2k` / `perf.column.alp_plain_scan_baseline.2k` owners enforcing at least 75% chunk-byte savings and no more than 5% p95 query regression. FSST codec version 1 has the retained `should_emit_cross_architecture_stable_fsst_bytes` full-CBC1 golden fixture plus sparse-null selected decoding, corrupt-unselected-value rejection, fallback/restart rebuild, and rename/drop lifecycle coverage. Its paired `perf.column.fsst_selective_scan.2k` / `perf.column.fsst_plain_scan_baseline.2k` owners require every candidate chunk to save at least 25% and the selective-query p95 to remain within 5% of forced plain. Each of the four candidate/baseline pairs owns an independent sampling group and alternates within each invocation so unrelated pairs cannot create sustained drift or bias the comparison.
- Locked UI install, production-dependency audit, generated-client freshness, tests, type checking, lint, and production build.
- Monaco sanitizer resolution is controlled by the scoped override in
  [`ui/package.json`](../ui/package.json). Release qualification requires a fresh
  locked production-dependency audit and the UI gates; dated resolved-version
  evidence is recorded in [Validation](testing/validation.md). Monaco's vendored
  import is routed to the audited dependency in production, development
  optimization and worker builds. Upstream dependency
  tracking remains [microsoft/monaco-editor#5352](https://github.com/microsoft/monaco-editor/issues/5352).
- Retained production-browser evidence records the Admin UI running against a real temporary Cassie process at desktop and mobile viewports. The Askr `0.4.4`, Askr UI `0.4.3`, `@askrjs/themes` `0.4.2`, and `@askrjs/monaco` `0.4.0` graph with Monaco `0.56.0` and DOMPurify `3.4.17` passed 121 repository tests, 26 desktop/mobile mock-browser cases, and 2 real-Cassie desktop/mobile production-browser cases together. Five repository tests qualify sanitizer resolution in production, dependency optimization and worker graphs, importer isolation and missing-dependency rejection; dated evidence is recorded in [Validation](testing/validation.md). Mock-browser evidence covers axe scans of login, empty workspace, controlled dialog, populated results, query failure, and mobile-sidebar states plus committed populated desktop light/dark and mobile open/closed screenshots. The production-browser case loads a fresh Monaco editor, immediately filters the schema tree, and rejects the historical `state.set() cannot be called during component render` console failure. Cassie isolates live query-text reactivity from Monaco host reconciliation so editor selection, history, completion, results, and theme changes preserve workspace state. The released packages resolve [askrjs/askr-monaco#22](https://github.com/askrjs/askr-monaco/issues/22) and [askrjs/askr-themes#62](https://github.com/askrjs/askr-themes/issues/62), so their application workarounds are removed. This evidence qualifies the listed Admin UI workflows at those versions; it does not establish project-wide capacity.
- Askr does not yet expose a lifecycle-owned dynamic keyed-query collection with bounded prefetch and aggregate state. Cassie therefore retains one narrow `DatabaseCatalogController` for lazy schema loading, three-request search prefetch, retry, aggregate progress, and abort-on-unmount without adding another schema cache. The upstream capability is tracked in [askrjs/askr#327](https://github.com/askrjs/askr/issues/327).

## Rollup and Retention Operator Contract

The durable expression and recovery contract is in [Rollup Lifecycle](rollup-lifecycle.md).

Rollup refresh and retention enforcement are local, single-node maintenance operations.
Rollups can be refreshed explicitly with `REFRESH ROLLUP <rollup>`. Retention supports explicit
`AT` enforcement and an externally ticked daily schedule; Cassie does not run a background
scheduler. Configure and operate the external tick loop using the
[retention scheduler guide](time-series-retention-scheduler.md). Repeating explicit retention
enforcement over unchanged state is supported: it deletes zero additional eligible rows.
Repeated rollup refreshes preserve the same aggregates and source generation.

The stable metric keys and their cumulative semantics are:

- `retention.enforcements`, `retention.deleted_rows`, `retention.skipped_rows`, and
  `retention.errors` count completed enforcement attempts, deleted source rows, rows skipped
  because they were invalid or referentially restricted, and failed attempts. The gauges
  `retention.last_policy` and `retention.last_error` identify the most recent policy and failure.
- `rollups.refreshes`, `rollups.rewrite_hits`, `rollups.fallback_scans`, and
  `rollups.stale_fallbacks` count completed refreshes, rollup-backed reads, authoritative-source
  fallbacks, and the stale subset of those fallbacks. The gauges `rollups.last_rollup` and
  `rollups.last_fallback_reason` identify the latest rollup activity.
- `rollups.incremental_groups_recomputed`, `rollups.last_incremental_groups`, and
  `rollups.last_incremental_fallback_reason` expose cumulative affected-group recomputation,
  the exact last group set, and why an update used a full refresh instead.
- `pg_catalog.pg_retention_policies` reports `schedule_state`, typed UTC `next_due_at` and
  `pending_cutoff`, pending batch counters, `last_successful_cutoff`, and sticky `last_failure`.
  A pending cutoff records the original `DUE AT` instant; its delete boundary is that instant
  minus the policy duration. The legacy `last_error` continues to clear after a successful retry.
- `pg_catalog.pg_maintenance_debt` is the durable recovery surface. `artifact`,
  `target_generation`, `retry_count`, `last_error`, and `fallback_reason` describe work that must
  be replayed before the derived artifact can serve reads.

Cancellation or resource exhaustion before durable source mutation returns an error and must not
be reported as successful enforcement or refresh. A failure after source mutation leaves the
source authoritative, records maintenance debt, and forces rollup reads to fall back until retry
completes. Restart automatically retries durable rollup debt. If debt remains or `retry_count`
continues increasing, preserve the database directory and diagnostics, correct the underlying
storage or resource condition, restart, and verify the debt row disappears before relying on the
rollup again.

The retained capacity owners are `perf.time_series.retention.100k` and
`perf.time_series.rollup_refresh.100k` on the `native-linux-amd64-disk` profile. Their artifacts
separate fixture setup from measured work and retain affected rows, storage activity, peak query
memory, configured workers, variance, and trust status. These 100k results are representative
evidence, not an SLO or an assertion that larger operator windows fit the same maintenance window.
Calendar-aware buckets, an internal background scheduler, distributed coordination, and
analytical projection lifecycle remain outside this contract.

## Pre-release Support Envelope

- PostgreSQL wire is the primary SQL interface; REST is secondary and administrative.
- Supported behavior follows the finite contracts, explicit exclusions and release-specific compatibility notes in [Feature Support](feature-support.md) and the [support policy](support-policy.md).
- Midge is the only storage layer. Cassie is permanently single-node and does not provide distributed SQL, cluster management, replication, consensus, sharding or rebalancing, cross-node transactions, distributed planning, remote query forwarding, or automatic cross-node repair.
- Release evidence includes the validation sequence in [Definition of Done](definition-of-done.md), UI production-dependency audit and gates, benchmark-owner compilation, and a disk-backed smoke run on the release commit.
- Smoke results are regression diagnostics, not service-level objectives or capacity claims.

## Remaining Deployment Evidence

[#849](https://github.com/cntryl/cassie/issues/849) owns the final production support envelope and evidence ledger.
Its prerequisite [#1742](https://github.com/cntryl/cassie/issues/1742), the selected relational semantics, is complete.
The selected scale and skew workloads have separate relational read-efficiency evidence.
[#1751](https://github.com/cntryl/cassie/issues/1751)

The maintainer withdrew the ECS verification, limited verification for this
work to GitHub Actions, and closed the four stand-alone issues as **Not planned**.
The evidence below remains missing for the corresponding deployment claims.
The ledger requires an explicit qualified, excluded, or blocked disposition for
each selected profile. [Recorded disposition](https://github.com/cntryl/cassie/issues/849#issuecomment-8227252997)

| Historical record | Evidence still missing |
| --- | --- |
| [#1567](https://github.com/cntryl/cassie/issues/1567) | Customer ECS verification with AWS-issued tokens, stock-driver TLS hostname verification, token expiry and reconnect, role-mapping revocation, and live ACM certificate rotation. |
| [#1689](https://github.com/cntryl/cassie/issues/1689) | Eight ARM64 Fargate/S3 profiles with exact results, fenced restart, resource limits, and scaling evidence. |
| [#1752](https://github.com/cntryl/cassie/issues/1752) | Complete same-revision native Tier 1–6 capacity bundles, including the two-hour soak, three comparable runs, and a predeclared holdout. |
| [#1753](https://github.com/cntryl/cassie/issues/1753) | Separate recovery rehearsals on the immutable release image for native Linux amd64 and arm64. |

Cassie uses published Midge 0.12.0, which needs [fresh
storage and versioned cloud buckets](storage-recovery-qualification.md#midge-0120-fresh-store-boundary-2026-12-31), and supports separate cloud runtime and
startup WAL replay allowances. On a finite Linux cgroup, the server caps
automatic cloud runtime at the same share used for local storage. It preserves
the original automatic replay allowance when the cap reduces runtime and replay
is unset. The server also defaults to two GNU libc arenas on eligible small
cloud cgroups and honors operator overrides. [Environment Variables](environment-variables.md#storage)

The Linux ARM64/Sqrzl image from #1778 qualified the default and reported
profiles at 512 MiB and 0.5 vCPU. The default left both storage memory settings
unset. Both profiles used 192 MiB for runtime storage, 256 MiB for startup WAL
replay and a 32 MiB runtime flush cap. Each ran 680 clients and acknowledged
4,080 commits, served live pgwire and REST reads, and shut down cleanly. The
default primary peaked at 172,584,960 cgroup bytes through shutdown. The reported
primary peaked at 166,330,368 bytes. Both recorded zero cgroup limit and OOM
events. For each profile, the replacement opened a distinct fresh cache at
writer epoch 2, verified all 680 checkpoints and 10,880 row payloads, and shut
down cleanly. [PR #1778](https://github.com/cntryl/cassie/pull/1778) · [Raw qualification results](https://github.com/cntryl/cassie/issues/1652#issuecomment-7539030619)

The same image returned native `ResourceLimit` before readiness at writer
epoch 2 with an 8 MiB replay allowance. A fresh-cache retry with 256 MiB at
epoch 3 recovered the exact 7,340,032-byte acknowledged payload and checkpoint,
accepted a new write and shut down cleanly. [Raw replay refusal and retry result](https://github.com/cntryl/cassie/issues/1652#issuecomment-7539030619)

The earlier matched 0.10.0 comparison held replay at 256 MiB. With 192 MiB of
runtime storage, the primary peaked at 469,680,128 cgroup bytes, recorded zero
limit and OOM events, and verified exact fresh-cache readback. With 256 MiB of
runtime storage, the primary recorded 43 limit events and the fixture stopped
before recovery.

The earlier recovery and orderly shutdown procedure covers rollback from
Midge 0.9.0 to 0.8.0. [#1771](https://github.com/cntryl/cassie/issues/1771) · [Midge migration guide](https://github.com/cntryl/midge/blob/53a9853bded3877c4ddecc2262d2465c0d4fa869/docs/operations/migration-guide.md#080-to-090)

Broader total-process memory accounting and qualification still need evidence. Measure
Linux cgroup memory separately from Cassie and Midge reservations. [Process memory #1652](https://github.com/cntryl/cassie/issues/1652)

The owned pgwire listener and the complete Tier 5 standard transport artifact
qualified under [#1750](https://github.com/cntryl/cassie/issues/1750).
[#1761](https://github.com/cntryl/cassie/issues/1761) tracks evidence to collect
if the HTTPS reset recurs.

Statement observability has a separate acceptance record. [#1614](https://github.com/cntryl/cassie/issues/1614)

- Database-image checksums detect content changes but do not authenticate who produced an image.
  Operators must follow the detached-signature and trusted-identity procedure in
  [Snapshot, Backup, Restore, and Repair](snapshot-restore.md) before streaming an image from an
  untrusted channel into `RESTORE`; Cassie intentionally does not define another signing format.

- Retain same-commit Tier 1–6 artifacts, including the two-hour Tier 6 soak,
  for `workstation-apple-m5-arm64-apfs` and the selected native Linux amd64 and
  arm64 profiles. Use three comparable native runs and a holdout to establish
  sustainable load, admission, cancellation and disk growth thresholds.
  Set `CASSIE_BENCH_SOAK_DURATION_SECONDS=7200` for the capacity campaign.
  Run `cargo run --locked -p cassie-bench-support --bin cassie-bench -- validate-capacity <stress-root>`
  on each bundle. This adds the two-hour configured and observed duration
  checks to the complete-suite validator. Record the predeclared holdout and
  compare matched runs separately.
- Follow [Cross-Architecture Release Rehearsal](cross-architecture-rehearsal.md)
  for startup, health, snapshot, restore to a fresh path, rebuild, repair,
  interruption and restart on each release architecture. Record elapsed
  times, operator actions, acknowledged state and query-visible results.
- Validate the support, upgrade compatibility, release rollback, and security response expectations
  in [Support, Release, and Security-Response Policy](support-policy.md) against a tagged release
  artifact and rehearsal evidence.

## Deployment Evidence Requirements

A production deployment or capacity claim must link to the exact commit, toolchain, deployment profile, configuration, fixture, complete owner-suite artifacts, restart or recovery evidence, resource-bound measurements, and known limitations. Evidence must include result correctness, selected access paths, fallback reasons, storage reads, candidates, peak accounted query memory, workers, and cancellation latency. Local fallback-storage results remain developer diagnostics.

Midge evidence owns persistence, durability, and recovery mechanics. Cassie readiness evidence owns logical layout compatibility, query-visible failure behavior, adapter integration, restart hydration, and query semantics over recovered data.

## Query Engine Target 1 Qualification Boundary

[Query Engine Target 1](query-engine-target.md) separates the finite PostgreSQL
wire/dialect/client, physical ColumnStore, CBM1 acceleration, typed relational
execution and embedding-vector retrieval axes. The
[invariant ownership ledger](query-engine-invariant-ownership.md) maps all baseline
obligations to child acceptance and existing operational owners.

The [finite type contract](type-contract.md) pins compatibility and explicit wire
exclusions. Its local and hosted qualification remains separate from typed
native adoption and release verification.

This foundation does not establish a broader measured operating envelope.
Mapped tests, fixed P0 defects, a completed milestone, trace
replay and short smoke runs remain distinct from retained native qualification.
[#1742](https://github.com/cntryl/cassie/issues/1742) closes the finite relational contract with exact execution
evidence. [#849](https://github.com/cntryl/cassie/issues/849) records the resulting production support envelope with
the qualified revision, image, profile, clients and observed limits. Existing
local diagnostic field contracts are documented in
[Local Diagnostics](local-diagnostics-contract.md).
