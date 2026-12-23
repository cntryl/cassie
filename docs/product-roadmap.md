# Product Roadmap

This document owns Cassie's product goal, scope, exclusions, release order, and future work. The unreleased 0.1.0 starting point is recorded in [Release Baseline](release-baseline.md). Current behavior and status live in [Feature Support](feature-support.md); production evidence and blockers live in [Production Readiness](production-readiness.md). The finite local schema/query/pgwire gate is defined in [Local Development Readiness](local-development-readiness.md).

Work is dependency-ordered. A later item does not begin while an earlier correctness or format dependency remains open.

## Product goal and scope

Cassie is a single-node read-model database for event-sourced and CQRS systems.
The event stream remains the source of truth. Projector processes maintain
durable read models through PostgreSQL wire using the documented Cassie SQL
contract; applications query those read models through standard drivers, ORMs,
psql and pgAdmin. PostgreSQL 18.6 is a semantic oracle for selected in-scope behavior. SQLite may
cross-check portable SQL semantics, and DuckDB may inform columnar analytical
execution and performance where the workload is comparable. These references
do not define full product parity or a suite-wide cross-engine score.

Cassie has never been released. The first planned release, v0.1.0 Projection
Store, is the initial MVP: it delivers the write and lifecycle path for
maintaining read models. The earlier 0.2.0 package value and former v0.3
Projection Store and v0.4 Query labels were unreleased development planning. The
feature sequence is v0.1.0 Projection Store, v0.2.0 Query and Retrieval,
v0.3.0 Composite Types and JSON Recordsets, v0.4.0 Named Enum Types, v0.5.0
Authoritative Columnar Tables, v0.6.0 Fast, Idiomatic Graphs, v0.7.0
Time-Series Read Models, v0.8.0 Bounded Analytical Read Models, v0.9.0
Predictable Graph Read Models, and v1.0.0 Production-Ready Read-Model Service.
[Release Milestones](release-milestones.md#milestone-names) lists the current
GitHub name of each.
Each milestone closes a product outcome and builds on the previous feature
milestone. Parser, binder, planner, executor, resource, and codebase-maintenance
work are acceptance dimensions within those product outcomes, not separate
milestones. On 2026-11-12 the v0.2.0 milestone was narrowed to stabilizing and
defect-proofing the delivered feature set; #817, #818, #828 and #829 moved to
v0.3.0 and #826 moved to v0.5.0. Remaining v0.2.0-era scope that was not
delivered (`row_to_json`/`array_to_json`, `IS JSON`, `JSON_VALUE`, `JSON_QUERY`
and `PASSING` under #810 — explicit `VARIADIC text[]` for
`json*_extract_path` is implemented — and the pgvector function-name surface
under #844) is deferred, not part of v0.2.0. The v1.0.0 outcome includes
workload-specific deployment, identity, observability, resource, and recovery
evidence; it does not add PostgreSQL parity or change Cassie's architectural
boundaries.

The bounded extension compatibility surface is part of v0.2.0: #843 owns the
selected `vector` and `pgcrypto` identities, including the `pgcrypto.digest`
SHA-256 path and extension catalog/lifecycle behavior. #844 owns vector SQL and
retrieval semantics. These are finite SQL compatibility shims, not extension
library loading or a PostgreSQL extension ABI promise.

Every issue and test must serve one of these five product areas:

1. **Projection writes**: idempotent `INSERT ... ON CONFLICT`, `UPDATE` and
   `DELETE`; the selected replay contract commits each event batch's row and
   derived-index mutations, duplicate ledger and checkpoint in one transaction
   in the owning database family. Retry the same deterministic batch after an
   uncertain outcome. Cassie-owned writes use Midge `Buffered` for local and
   memory storage and `CloudAsync` for cloud storage. Requests for synchronous durability
   are rejected. [#1270](https://github.com/cntryl/cassie/issues/1270) records the
   earlier strict-profile atomic publication and bounded local recovery evidence.
   PostgreSQL projector mode and broader buffered and cloud recovery qualification
   are tracked under [#1271](https://github.com/cntryl/cassie/issues/1271). The
   public checkpoint view's same-snapshot behavior is tracked under
   [#1272](https://github.com/cntryl/cassie/issues/1272).
   Cassie does not use cross-database transactions. `COPY` and
   `TRUNCATE` support rebuilds. There is no separate checkpoint or rebuild API.
2. **Read-model lifecycle**: create, alter and drop schemas, tables, scalar
   indexes, views and materialized views; selected database-scoped DDL publishes
   with row changes in one Midge family; rebuild into a staging table and
   rename-swap; restart and recovery.
3. **Queries**: the explicitly documented `SELECT` behavior, types, functions
   and operators needed by read-model workloads. PostgreSQL compatibility is
   selected per behavior and recorded in the feature-support and compatibility
   contracts; it does not imply support for every PostgreSQL type or function.
4. **Retrieval**: full-text, pgvector-syntax vector, hybrid search and graph
   queries over projector-maintained read models.
5. **Client surface**: pgwire, prepared statements, session settings, selected
   projector/reader access controls, and the catalog queries that drivers,
   ORMs, migration tools and admin clients issue.

The rule is: Cassie implements a documented read-model contract, not PostgreSQL
server parity. A PostgreSQL statement used by a client or migration tool is in
scope only when the roadmap, feature-support record and owning issue define its
behavior. Compatibility shims may accept a client workflow without implementing
the corresponding PostgreSQL server feature.

Permanent exclusions include distributed SQL and cluster coordination, full
PostgreSQL server/extension parity, PL/pgSQL and other stored-program execution,
trigger-based business logic, replication, and a second storage abstraction.
Specific unsupported SQL forms are listed in the feature and compatibility
contracts and must fail deterministically. The former full PostgreSQL 18.6
core-SQL/PL/pgSQL program (#791–#793) was closed as superseded; its remaining
work does not override these product boundaries. Features from that former
program remain active only when a current milestone issue gives them a bounded
read-model purpose. Other parity requests stay outside the release plan unless
a future product decision adds them to the roadmap.

## Planning gates

Each feature milestone is a shippable release. Complete the required local
validation on the exact release commit. On 2026-11-04 the user directed that
GitHub Actions should be enabled and that delivery should use stacked PRs and
parallel isolated worktrees. The live permission readback reports `enabled: true`.
Normal push and pull-request workflows are authorized. Verify required checks on
each final PR head before merging in dependency order. Historical blocked or
canceled workflow results retain their original status.

The dates below are planning targets set on 2026-10-20, not capacity-backed
forecasts. They assume one serial delivery lane and the written exit criteria
only. Recheck progress each Friday. The current issue counts and merged PR rate
do not establish engineering capacity, so keep these dates visible and reforecast
explicitly when a gate slips.

| Target date | Gate | Exit condition | Status |
| --- | --- | --- | --- |
| 2026-10-23 | Historical replay contract | Prove recovery for the earlier two-transaction replay design. | Historical local evidence from 2026-10-20 is superseded by the atomic contract; see [#1270](https://github.com/cntryl/cassie/issues/1270) for current qualification. |
| 2026-10-30 | Initial MVP scope freeze (pre-release planning label) | Map every issue assigned to the projection-store milestone to a written exit criterion; move unrelated compatibility and production-qualification work out of the milestone. Add no new work unless it closes a written exit criterion or resolves a confirmed MVP blocker. | Complete; the selected client and wire scopes (#777/#780), COPY ingress (#846), catalog/TypeInfo work (#817), table/rebuild lifecycle (#826), and scalar-index lifecycle (#842) are recorded against their merged evidence. The selected MVP is the v0.1.0 starting point; broader query/client behavior is assigned to v0.2.0 where it supports a named read-model workflow. The exact release commit still needs its own gate. Actions permission reports enabled, but the no-dispatch instruction remains active; no backend workflow result is claimed. |

The historical replay recovery proof does not qualify the selected atomic
contract; #1270 records the later recovery and executable evidence. v0.1.0 is the MVP
feature release, not approval to replace a
production hosted PostgreSQL service. Production replacement requires the
v1.0.0 service outcome, its operational evidence, and workload-specific
migration evidence.

The local-development release gate is tracked separately from production
qualification. It requires the selected schema and index lifecycle, relational
query combinations, and pgwire/client workflows in
[Local Development Readiness](local-development-readiness.md). Passing this
gate does not establish broader PostgreSQL compatibility or production support.

The [v0.1.0 scope map](v0.1-scope-map.md) records the bounded MVP contract.
The current open issue-to-release assignment is maintained in
[Release Milestones](release-milestones.md); all currently open issues are
assigned to an active product milestone. The future sequence is v0.7.0
[#16](https://github.com/cntryl/cassie/milestone/16), v0.8.0
[#18](https://github.com/cntryl/cassie/milestone/18), v0.9.0
[#17](https://github.com/cntryl/cassie/milestone/17), and v1.0.0
[#23](https://github.com/cntryl/cassie/milestone/23); exact target dates remain
TBD until capacity-backed forecasts are available. The v0.1–v0.5 GitHub
milestones were previously closed with no open issues; #1630 has since returned
v0.1.0 to active issue tracking. Dependency refresh [#1743](https://github.com/cntryl/cassie/issues/1743) precedes new
projection transaction latency evidence in [#1630](https://github.com/cntryl/cassie/issues/1630). Milestone state is backlog state, not proof of
release publication or exact-head qualification. The v0.6.0
[graph milestone](https://github.com/cntryl/cassie/milestone/13) has its finite
implementation and closeout evidence in the [graph qualification record](graph-v060-qualification.md).
Mapped property graphs, `GRAPH_TABLE`, typed paths and weighted paths read the
statement's mapped tables through ordinary transactional indexes, with exact
fallback. The legacy graph feature was removed without conversion. The
[contract](graph-v060-contract.md) and [guide](graph-guide.md) define the supported
surface. The qualification review records that noisy local timing evidence is not release or capacity qualification.
The separate [replay durability and throughput milestone](https://github.com/cntryl/cassie/milestone/14)
tracks atomic replay, public checkpoint-view snapshot correctness, and workload evidence.

## Feature releases

| Milestone | Target date | Ships |
| --- | --- | --- |
| [[100.000] - Foundational work: projection store](https://github.com/cntryl/cassie/milestone/7) | 2026-12-11 | MVP: a projector maintains durable read models on one Cassie node through the selected PostgreSQL-wire write contract. The replay contract uses one owning-family transaction for projection rows, transactional derived maintenance, duplicate ledger and checkpoint; #1270 qualified its atomic publication and bounded local recovery. The release also covers schema/object lifecycle, rebuild operations, and named driver/ORM/psql workflows. It excludes cross-database transactions and full PostgreSQL parity. |
| [[201.000] - Query and retrieval basic functionality](https://github.com/cntryl/cassie/milestone/8) | 2027-04-09 | The finite read-side contract for read-model workloads: selected relational SQL, transaction/query semantics, types and functions, catalog/client support, role-based projector and reader access, and full-text, vector and hybrid retrieval. Tracked closeout includes [#1742](https://github.com/cntryl/cassie/issues/1742) and its four relational qualification children tracked in [Release Milestones](release-milestones.md#v020-query-and-retrieval), #1687 repeatable-read history bounds, and #1365 representative vector recall evidence. The temporal correctness issue #1737 was completed by PR #1740. Each capability is bounded by Feature Support and its live issue criteria; this is not PostgreSQL-wide syntax or semantics. |
| [[202.000] - Composite types and JSON recordsets basic functionality](https://github.com/cntryl/cassie/milestone/12) | TBD | Composite and domain type behavior, object-identifier conversions, catalog introspection and JSON recordsets. Its issue milestone is closed; composite arrays for graph paths remain a separate v0.6 prerequisite. |
| [[203.000] - Named enum types basic functionality](https://github.com/cntryl/cassie/milestone/11) | TBD | The finite named ENUM scope in #827. Its issue milestone is closed; this does not add general PostgreSQL type or catalog parity. |
| [[204.000] - Authoritative columnar tables basic functionality](https://github.com/cntryl/cassie/milestone/10) | TBD | Add an opt-in per-table column-authoritative layout alongside row-authoritative tables, with a versioned contract, durable recovery, mixed-mode queries and writes, constraints, derived indexes, and explicit conversion/image behavior. Midge remains the only storage layer. |
| [[205.000] - Graphs basic functionality](https://github.com/cntryl/cassie/milestone/13) | TBD | Graph queries and native paths over projector-maintained tables, with transaction, correctness, client and resource evidence defined by the graph contract. Features are delivered on exact reads first and fast adjacency reads last; the legacy `CREATE GRAPH` feature is removed without conversion. Delivered: mapped graph DDL, `GRAPH_TABLE`, native path types, weighted paths, indexed/exact read bounds, EXPLAIN, two real-client workflows, an executed [guide](graph-guide.md), and tier 1-3 plus topology-axis benchmarks. The [qualification record](graph-v060-qualification.md) retains actual outcomes; local timing quality does not establish a regression baseline or capacity claim. |
| [[206.000] - Time-series read models basic functionality](https://github.com/cntryl/cassie/milestone/16) | TBD | Complete the bounded time-series read-model workload on top of projection storage and query/retrieval behavior. [#1350](https://github.com/cntryl/cassie/issues/1350) owns the mixed ingest, backfill, read, rollup and retention workload, including post-reopen results. |
| [[204.100] - Analytical read model optimization work](https://github.com/cntryl/cassie/milestone/18) | TBD | Deliver measured columnar advantage and typed column execution on the v0.5 storage feature and v0.7 time-series workload. Open issues: [#1360](https://github.com/cntryl/cassie/issues/1360), [#1602](https://github.com/cntryl/cassie/issues/1602), [#1748](https://github.com/cntryl/cassie/issues/1748), and [#1674](https://github.com/cntryl/cassie/issues/1674). #1748 bounds eligible paginated count and cumulative window work after ordering. #1674 depends on a suitable published Midge API. |
| [[205.100] - Graph optimization work](https://github.com/cntryl/cassie/milestone/17) | TBD | Build on v0.6 graph semantics and v0.8 bounded execution to deliver documented graph-cost bounds. [#1355](https://github.com/cntryl/cassie/issues/1355) owns topology cost evidence on its registered memory profile and separate applicable native disk comparisons. |
| [[300.000] - Production readiness and evidence](https://github.com/cntryl/cassie/milestone/23) | TBD | Close the product deployment outcome across named deployment profiles, workload-specific identity and pgwire TLS operations, observability, bounded process memory, and Fargate evidence. Open issues: [#1567](https://github.com/cntryl/cassie/issues/1567), [#1599](https://github.com/cntryl/cassie/issues/1599), [#1614](https://github.com/cntryl/cassie/issues/1614), [#1652](https://github.com/cntryl/cassie/issues/1652), [#1689](https://github.com/cntryl/cassie/issues/1689), and [#849](https://github.com/cntryl/cassie/issues/849) with its five [production evidence children](production-readiness.md#remaining-deployment-evidence). #1652 tracks constrained cloud qualification and the separate replay budget contract. |

## Product milestone exit contract

Every release issue must name the user workload it completes and the supported
contract for that workload. Parser, binder, planner, executor, memory, and
maintenance changes belong to an issue only when they establish that product
behavior.

- **SQL and client behavior:** specify accepted and rejected syntax, binding,
  plan visibility, result rows, types/OIDs, NULL and ordering behavior, pgwire
  metadata, transactions, and stable error states.
- **Semantic evidence:** use PostgreSQL 18.6 for selected PostgreSQL behavior;
  use SQLite for portable SQL cross-checks and DuckDB for comparable analytical
  workloads. Record the exact comparison surface; none is a parity target.
- **Bounded operation:** define memory, cancellation, concurrency, fallback,
  and recovery criteria where the workload uses them. Persistent or transactional
  features must retain their crash/restart and visibility requirements.
- **Performance claims:** retain representative data, query shape, plan, resource
  measurements, exact source identity, and tiered benchmark results. A microbench
  or cross-engine score alone does not qualify the product claim.
- **Milestone closeout:** complete dependencies and acceptance criteria for every
  assigned issue, update feature support and operator docs, and retain the exact
  local and hosted release evidence. A dependency blocker remains open with its
  next action; it is not treated as a completed milestone.

The [v0.5.0 release qualification record](v0.5-release-qualification.md) maps every milestone issue to its finite acceptance evidence and actual validation status.

The v1.0.0 product exit evidence is maintained in [Production Readiness](production-readiness.md) and the release checklist. It covers representative-scale resources, concurrency, recovery, operations, and release evidence; the milestone is a user-facing deployment outcome, while its evidence documents support limits.

Requests for additional type families enter a release milestone only after the
current Type Contract selects their logical identity, SQL and wire semantics,
and durable representation where required. Already implemented native
families are part of the current type inventory; unselected requests such as
range, XML, geometric and money types remain proposals outside v0.2 until
selected for a documented read-model use case.

Failing tests are the implementation backlog: implement the behavior; never
ignore, skip or weaken a test. A test for an out-of-scope capability is
removed, not implemented.

## v1.0.0 Product Outcome Evidence

These evidence requirements support the Production-Ready Read-Model Service milestone; they are acceptance dimensions for that product outcome, not a codebase-maintenance milestone.

- define named disk-backed deployment profiles;
- retain complete same-commit benchmark manifests at representative scale and concurrency;
- establish latency, capacity, cancellation, and recovery objectives per profile;
- exercise backup, restore, rebuild, repair, and failure-injection runbooks;
- change documented feature scope only when implementation, compatibility, performance, and readiness owners agree.

## Typed Column Execution Target

The finite [Query Engine Target 1](query-engine-target.md) and complete
[ownership ledger](query-engine-invariant-ownership.md) remain engineering
references for semantic gates, invariant ownership, and qualification. Their
former issue sequence (#747–#781) is closed; the sequence is not a separate
feature milestone. New parser, binder, planner, executor, or resource work must
close a named behavior in the active product milestone and use that milestone's
source contract, semantic oracle, and workload evidence. Existing CBM1 codecs
and selected column acceleration do not by themselves qualify a shared typed
relational pipeline.

1. Contracts and correctness: retain the merged [#748](https://github.com/cntryl/cassie/issues/748)/[#749](https://github.com/cntryl/cassie/issues/749)/[#750](https://github.com/cntryl/cassie/issues/750) repairs, [#432](https://github.com/cntryl/cassie/issues/432) Boolean contract and [#751](https://github.com/cntryl/cassie/issues/751)/[#754](https://github.com/cntryl/cassie/issues/754) foundation;
   retain the merged [finite type/codec contract](type-contract.md) in [#752](https://github.com/cntryl/cassie/issues/752) and the [private batch/view contract](typed-batch-contract.md) in [#753](https://github.com/cntryl/cassie/issues/753).
   [PR #790](https://github.com/cntryl/cassie/pull/790), commit
   `9ff42bc05c374f478a12a29caf7537268215e665`, completed #753 and the selected
   #755 bounded wire-cycle [contract](pgwire-transaction-contract.md), including validation and merge/closure readback.
2. Typed batches and streaming: [#756](https://github.com/cntryl/cassie/issues/756) followed [#753](https://github.com/cntryl/cassie/issues/753)/[#749](https://github.com/cntryl/cassie/issues/749)/[#432](https://github.com/cntryl/cassie/issues/432)/[#755](https://github.com/cntryl/cassie/issues/755) and delivered the first selected
   scan/filter/projection slice with bounded scalar fallback and admitted row/wire
   conversion. [#757](https://github.com/cntryl/cassie/issues/757) followed [#755](https://github.com/cntryl/cassie/issues/755)/[#752](https://github.com/cntryl/cassie/issues/752) and qualified selected portal ownership.
   [PR #851](https://github.com/cntryl/cassie/pull/851), commit
   `4a09c41a3670dad3a4c4c2b7ef7583327c37ab6b`, records both finite closures and
   [executed witnesses](typed-pipeline-acceptance.md). Milestones 1 and 2 closed
   on 2026-10-11; complete relational integration and qualification remain separate.
3. Relational kernels: Target 1 issues #758–#762 are historical records. The finite scalar/row/IN/ANY/ALL subset from #762 is implemented; #761 broad qualification and residual profile evidence were deferred, not completed. Current v0.2 feature-owner qualification is tracked in [#1742](https://github.com/cntryl/cassie/issues/1742).
4. Storage and retrieval qualification: [#763](https://github.com/cntryl/cassie/issues/763)–[#776](https://github.com/cntryl/cassie/issues/776) follow their individual ledger
   dependencies for visibility, constraints, cache/auth, columns/codecs, derived
   state, providers, ANN/text/hybrid/graph/time-series and portable kernel laws.
   Retain #763's completed finite Data-family statement-view and immutable-overlay
   prerequisite from [PR #871](https://github.com/cntryl/cassie/pull/871), commit
   `ce72a23f2d0a3cdb9a811107aec7629151fcd319`. Selected same-family
   transactional-catalog runtime is part of the 0.1.0 projection-store
   baseline. The finite atomic-publication behavior required by v0.2.0 table
   forms remains under #833, consumed by #826 and #839. Higher isolation and
   wider conflict-wait behavior is assigned to #819 in v0.2.0. The former
   parity program is closed and is not a dependency.
5. Compatibility and release evidence: [#777](https://github.com/cntryl/cassie/issues/777)–[#780](https://github.com/cntryl/cassie/issues/780) qualified the
   selected client/wire/control/cross-path subset. [#1742](https://github.com/cntryl/cassie/issues/1742) owns the
   remaining selected relational qualification. [#849](https://github.com/cntryl/cassie/issues/849) consolidates
   native workload efficiency, capacity, soak and recovery evidence for the
   exact revision, image and deployment profile.

No public batch API, persistent encoding, migration, new numeric/temporal/extension
ABI, disk spilling or distributed execution is selected by these tracking stages.
Portable kernels are the oracle; optional SIMD requires measured benefit and
explicit feature/alignment/tail/mask semantics. A later stage waits for its named
dependencies; mapped source/tests and issue closure do not establish support.


## Query Depth

- Qualify query families through their documented evidence criteria.
- Use the completed [Query Qualification Evidence](query-promotion-evidence.md) inventory when
  reviewing each query family; retain its seeded differential and metamorphic evidence
  instead of duplicating family-specific corruption, cancellation, or resource-control suites.
- Keep feedback-informed planning and checkpointed switching observable and opt-in until representative workloads justify default enablement.

## Compatibility Depth

- Expand sqlx, Diesel, psql, and pgAdmin workflow probes without implying full PostgreSQL parity.
- Add catalog rows or protocol behavior only for documented read-model client workflows.
- Keep unsupported isolation, extension, distributed, trigger, and business-procedure behavior explicit.

## Operational Scale

- Improve local capacity, health, drain-state, and projection diagnostics that external operators can consume.
- Keep all routing decisions, placement, failover, data movement, and fleet coordination external.
- Distributed SQL, cluster management, membership, replication, consensus, sharding or rebalancing, cross-node transactions, distributed planning, remote query forwarding, and automatic cross-node repair are permanent non-goals, not future roadmap items.
- Keep Midge as the only persistence layer and dependency owner for durability and recovery mechanics.
