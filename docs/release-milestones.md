# Release Milestones

This page maps the live open issue backlog across the product sequence v0.1.0
through v1.0.0. Each milestone closes a significant user-facing product outcome
and builds on earlier delivered capabilities; parser, binder, planner, executor,
benchmark, and maintenance tasks qualify those outcomes instead of becoming
standalone milestones. The [Product Roadmap](product-roadmap.md) owns release
purpose and scope. GitHub milestone membership and native issue dependencies
are the live delivery record. All currently open issues are assigned below;
future target dates remain TBD.

## Milestone names

The GitHub milestones have been renamed. Headings and links here use
the current names. Version names such as v0.2.0 remain in running text and in
older pages, and mean the milestones in this table.

| Earlier name | GitHub milestone |
|---|---|
| v0.1.0 Projection Store | [[100.000] - Foundational work: projection store](https://github.com/cntryl/cassie/milestone/7) |
| v0.2.0 Query and Retrieval | [[201.000] - Query and retrieval basic functionality](https://github.com/cntryl/cassie/milestone/8) |
| v0.3.0 Composite Types and JSON Recordsets | [[202.000] - Composite types and JSON recordsets basic functionality](https://github.com/cntryl/cassie/milestone/12) |
| v0.4.0 Named Enum Types | [[203.000] - Named enum types basic functionality](https://github.com/cntryl/cassie/milestone/11) |
| v0.5.0 Authoritative Columnar Tables | [[204.000] - Authoritative columnar tables basic functionality](https://github.com/cntryl/cassie/milestone/10) |
| v0.6.0 Fast, Idiomatic Graphs | [[205.000] - Graphs basic functionality](https://github.com/cntryl/cassie/milestone/13) |
| v0.7.0 Time-Series Read Models | [[206.000] - Time-series read models basic functionality](https://github.com/cntryl/cassie/milestone/16) |
| v0.8.0 Bounded Analytical Read Models | [[204.100] - Analytical read model optimization work](https://github.com/cntryl/cassie/milestone/18) |
| v0.9.0 Predictable Graph Read Models | [[205.100] - Graph optimization work](https://github.com/cntryl/cassie/milestone/17) |
| v1.0.0 Production-Ready Read-Model Service | [[300.000] - Production readiness and evidence](https://github.com/cntryl/cassie/milestone/23) |
| None | [[100.100] - Foundational optimization work: projection store and pgwire](https://github.com/cntryl/cassie/milestone/25) |
| None | [[201.100] - Query and retrieval optimization work](https://github.com/cntryl/cassie/milestone/24) |

## [100.000] - Foundational work: projection store

This is Cassie's actual unreleased starting point. It establishes durable
single-node projection writes, replay recovery, schema/object lifecycle,
rebuild, and the selected PostgreSQL-wire and named-client workflows. The
remaining transaction latency work in [#1630](https://github.com/cntryl/cassie/issues/1630)
is tracked under [100.100].
The former v0.2.0 package value and the former v0.3 Projection Store/v0.4 Query
planning labels are not prior releases or compatibility commitments. The exact
v0.1.0 release commit still requires its own local gate. Baseline/recovery PR
[#1144](https://github.com/cntryl/cassie/pull/1144) merged as
`b9afc913fd1e65d1888df922f1d33e280f08f611` on 2026-10-30. The user directed
that Actions should be enabled on 2026-11-04; normal push and PR checks are
authorized under the updated `AGENTS.md`.

The GitHub milestone has no open issues. The release record must cite the exact
qualified revision and image.

## [100.100] - Foundational optimization work: projection store and pgwire

Work on the cost and the concurrency of writes, sessions and the wire protocol.

| Issue | Outcome |
| --- | --- |
| [#2001](https://github.com/cntryl/cassie/issues/2001) | A snapshot or a schema change beside a slow statement no longer holds up every new statement |
| [#1630](https://github.com/cntryl/cassie/issues/1630) | A one-row projection transaction is acknowledged within the documented target |
| [#1867](https://github.com/cntryl/cassie/issues/1867) | Read fallback, portals and shared scans keep their snapshot and release what they hold |
| [#1871](https://github.com/cntryl/cassie/issues/1871) | Kept plans are measured under mixed projection traffic |
| [#1872](https://github.com/cntryl/cassie/issues/1872) | Parent lookups for foreign keys stay bounded for every key type |
| [#1874](https://github.com/cntryl/cassie/issues/1874) | Waiting for a query worker does not wake every waiter |

## [201.000] - Query and retrieval basic functionality

This release adds the finite read-side SQL and retrieval feature on top of the
0.1.0 projection store. Scope is grouped by observable behavior:

- Relational expressions and predicates: finite scalar subqueries were delivered under #762; current selected-profile qualification is #1742. Existing expression/function slices remain recorded under #796, #798, #799, and #800.
- Arrays, table functions, JSON, and collection aggregates: #807–#811 (#829's
  recordset work moved to v0.3.0).
- Aggregate/window behavior and numeric/time functions: #805, #806, #813,
  #815.
- Type and catalog support: moved to v0.3.0 on 2026-11-12 (#817, #818, #828,
  #829).
- Transaction snapshots, table DDL, authorization, and schema evolution:
  #819, #831, #833, #839 (#826 moved to v0.5.0).
- Row-authoritative index behavior and object comments: #842, #845.
- Bounded extension and retrieval compatibility: #843, #844.
- Synchronized cancellation correctness probes for query and retrieval paths:
  #954.

### Open issues

| Issue | Outcome |
| --- | --- |
| [#2003](https://github.com/cntryl/cassie/issues/2003) | Unique indexes on an array element or a renamed mixed-case column refuse duplicates |
| [#2004](https://github.com/cntryl/cassie/issues/2004) | An undeclared parameter takes the type of the column it is compared with, for every column type |
| [#2007](https://github.com/cntryl/cassie/issues/2007) | Row lists, mixed-type conditionals and typed defaults are accepted |
| [#1365](https://github.com/cntryl/cassie/issues/1365) | Representative vector recall and latency evidence |

### Relational qualification closeout

[#1742](https://github.com/cntryl/cassie/issues/1742) is complete. It consolidated one evidence matrix for a frozen
revision, reused the #1381–#1390 workflows and qualified the uncovered cases
against PostgreSQL 18.6, with SQLite checks for portable results.

| Child | Qualification |
| --- | --- |
| [#1744](https://github.com/cntryl/cassie/issues/1744) | Relational parser, binder, error and path selection matrix |
| [#1745](https://github.com/cntryl/cassie/issues/1745) | Common row-expression types, arrays and wire descriptors |
| [#1746](https://github.com/cntryl/cassie/issues/1746) | JSONB keys in recursive and persisted indexed reads |
| [#1747](https://github.com/cntryl/cassie/issues/1747) | Documented regular expression and quantified pattern forms |

### Stacked delivery bundles selected 2026-11-04 (historical; #817, #818, #826, #828 and #829 have since moved to v0.3.0/v0.5.0)

The user requested a handful of related feature PRs, stacked without waiting for
parent review completion, with independent work in isolated worktrees. A
contract/process foundation PR precedes these five logical bundles:

| Bundle | Issues | Dependency and acceptance boundary |
| --- | --- | --- |
| Boolean and scalar functions | #805, #813, #815 | Existing aggregate/math/time prerequisites are closed. Qualify current implementations and repair confirmed defects, including execution-boundary cancellation. |
| Query expressions and arrays | #762, #796, #798, #799, #800, #807, #808 | Resolve casts/subqueries before dependent arrays and set functions. Persisted null-safe definitions use the current-format contract; no pre-release migration or old-reader compatibility is required. |
| Row lifecycle, snapshots and type catalogs | #817, #818, #819, #826, #828, #833, #839, #842 | Complete selected catalog publication before dependent table/type evolution; casts precede object pseudo-types. Verify direct Midge retained-view support before snapshot runtime. |
| JSON, collection/statistical functions and cancellation | #806, #809, #810, #811, #829, #954 | JSON operators precede construction; arrays, table functions and named records precede dependent collections/recordsets. Reconcile all named cancellation fixtures against current source. |
| Reader/projector access and extension retrieval | #831, #843, #844, #845 | Catalog identities precede grants/comments/extensions; extension identity precedes the selected vector descriptor/retrieval profile. |

The table records logical ownership, not completed acceptance or a limit on
necessary review splits. Agents may prepare independent increments in parallel;
combine them into their coherent bundle before its final gate. Children target
parent branches, merges follow prerequisite order, and rebases require affected
validation and review again on the final head. Do not close an issue from an
agent report, authored test, Jev probability, or a partial implementation.

Every issue must retain a finite Cassie contract and the named read-model or
client workflow that requires it. Full PostgreSQL parity is out of scope.
In particular, #826 and #842 cover row-authoritative tables; column authority
and its derived indexes belong to v0.5.0.

## [201.000] narrowing (2026-11-12)

v0.2.0 is now "stabilize the delivered feature set and make it defect-free";
new features moved to later milestones. On 2026-11-12 #817, #818, #828 and #829
moved to v0.3.0 and #826 moved to v0.5.0. Forms not delivered under #810
(`row_to_json`/`array_to_json`, `IS JSON`, `JSON_VALUE`, `JSON_QUERY`,
`PASSING`; explicit `VARIADIC text[]` for `json*_extract_path` is implemented) and the #844 pgvector
function-name surface are deferred and are not v0.2.0 acceptance criteria. The closeout items qualify delivered behavior: [#1742](https://github.com/cntryl/cassie/issues/1742) qualified the selected relational profile and [#1687](https://github.com/cntryl/cassie/issues/1687) bounded repeatable-read history across database families, both complete; [#1365](https://github.com/cntryl/cassie/issues/1365) adds representative vector recall and latency evidence. The `DATE + TIMETZ` infinity and range defect #1737 was completed by [PR #1740](https://github.com/cntryl/cassie/pull/1740). These are finite query
and retrieval acceptance criteria, not a general SQL-parity program.

## [201.100] - Query and retrieval optimization work

Work on the speed of ordinary queries. [#1864](https://github.com/cntryl/cassie/issues/1864) orders it and records the
comparison with PostgreSQL, whose 14 queries are a yardstick and not a target.

| Issue | Outcome |
| --- | --- |
| [#2005](https://github.com/cntryl/cassie/issues/2005) | Running totals take time in proportion to the rows |
| [#1860](https://github.com/cntryl/cassie/issues/1860) | Complete. Cast tuple cursors and equivalent OR predicates use bounded ordered index work |
| [#1870](https://github.com/cntryl/cassie/issues/1870) | Tables with later, dropped or omitted columns, and more column types, use the fast read path |
| [#2006](https://github.com/cntryl/cassie/issues/2006) | `LATERAL` and `ARRAY` subqueries read their source once |
| [#1869](https://github.com/cntryl/cassie/issues/1869) | `EXPLAIN ANALYZE` reports what ran |
| [#1851](https://github.com/cntryl/cassie/issues/1851) | Joins and aggregates run column at a time in one general executor |
| [#1875](https://github.com/cntryl/cassie/issues/1875) | Scans read finished column segments in place |
| [#1674](https://github.com/cntryl/cassie/issues/1674) | A sort larger than its memory budget uses local disk |
| [#1866](https://github.com/cntryl/cassie/issues/1866) | One set of answers is checked across all execution paths |
| [#1856](https://github.com/cntryl/cassie/issues/1856) | Reduce statement feedback overhead on repeated reads |
| [#1859](https://github.com/cntryl/cassie/issues/1859) | Complete. Primary-key lookup with residual predicates reads at most one named row |
| [#1861](https://github.com/cntryl/cassie/issues/1861) | Complete. Checkpoint left join uses bounded index probes with observed merge work |
| [#2046](https://github.com/cntryl/cassie/issues/2046) | Complete. Frequent-term ranking retains one posting block, document statistics record and bounded result heap |

## [202.000] - Composite types and JSON recordsets basic functionality

Milestone 12 held #817 (catalog introspection), #818 (object identifiers), #828
(composite and domain types) and #829 (JSON recordsets). The GitHub milestone
is closed with no open issues. This does not establish composite-array support
for graph paths, release publication, or exact-head qualification.

## [203.000] - Named enum types basic functionality

This milestone contained #827 and is closed with no open issues. Its acceptance scope is named ENUM
creation, lookup, alteration and drop, plus literal, parameter, cast,
comparison, array and result identities. The milestone
does not imply general PostgreSQL type or catalog parity; its target date is
TBD.

## [204.000] - Authoritative columnar tables basic functionality

This is a substantial storage feature, not a relabeling of existing derived
column-batch indexes. #1105 defines the contract; #1106 adds table-mode DDL and
metadata; #1107 implements authoritative storage and recovery; #1108 adds
atomic mixed-mode writes; #1109 covers mixed-mode queries; #1110 covers
constraints; #1111 covers derived indexes; and #1112 covers conversion and
database images. Midge remains the only storage layer. The GitHub milestone is
closed with no open issues; see [qualification](v0.5-release-qualification.md)
for evidence and remaining release gates. Its historical native blocker edges
preserved the stated order: #1106 follows #1105; #1107
follows #1105/#1106; #1108 follows #1105–#1107; #1109 follows #1105–#1108;
#1110 follows #1105–#1107; #1111 follows #1105/#1107; and #1112 follows
#1105–#1108. The row-authoritative DDL issue #826 also waits on #833; schema
evolution #839 already waits on #833.

## [205.000] - Graphs basic functionality

The [graph milestone](https://github.com/cntryl/cassie/milestone/13) delivers
property graph queries over projector-maintained tables through PostgreSQL
clients. The [contract](graph-v060-contract.md) and [guide](graph-guide.md)
define its finite surface. Mapped graphs, `GRAPH_TABLE`, native paths and
weighted paths use ordinary transactional indexes with exact fallback; the
legacy graph feature was removed without conversion.

The [qualification record](graph-v060-qualification.md) retains the complete
locked suite and affected checks, two native-client workflows, read-bound and
EXPLAIN owners, 100k weighted routes and nine topology points. The qualification review found all scenario correctness checks passed, but
several local timing rows failed quality. A
feature-milestone closeout is distinct from publication or production capacity.

Delivery order, by owner decision of 2026-11-15: mapped graphs (#1255), native
path types (#1268), the `GRAPH_TABLE` surface (#1256), exact execution (#1257
and the transaction-view part of #1254), weighted paths and removal of the
legacy graph feature without conversion (#1258), fast reads (#1253, the
read-bound part of #1254, and #1259), then qualification (#1260). Query
execution now uses the delivered indexed read paths and controlled exact fallback.

## [206.000] - Time-series read models basic functionality

This product outcome follows v0.6 and builds on its delivered graph and read
paths, while consuming the v0.1 projection and v0.2 query/retrieval contracts.
It completes the bounded time-series read-model workload, with parser/binding,
plan selection, execution, result semantics, and resource
limits accepted together against its documented use cases. [#1350](https://github.com/cntryl/cassie/issues/1350)
requires exact range pages, rollups and retained rows during the mixed workload
and after reopen. Retain the observed Tier 5 retention memory refusal when
qualifying the declared budget and workload.

## [204.100] - Analytical read model optimization work

This outcome builds on v0.7, using v0.5 authoritative columnar tables and the
new time-series workload as earlier foundations. It closes the end-to-end
analytical product path with typed column execution and workload-measured
advantage, including a correct bounded fallback.
[#1360](https://github.com/cntryl/cassie/issues/1360) owns the paired heap comparison and [#1602](https://github.com/cntryl/cassie/issues/1602) owns typed
column operator eligibility.

## [205.100] - Graph optimization work

This outcome follows v0.8 and combines its bounded execution foundation with
the graph semantics delivered in v0.6. It closes the supported graph-cost
envelope for named read-model workloads, with deterministic bounds, fallback
behavior, and observable plans.
[#1355](https://github.com/cntryl/cassie/issues/1355) requires the registered memory profile for topology measurements
and separate native disk artifacts for applicable production cases.

## [300.000] - Production readiness and evidence

This final product outcome builds on v0.1.0 through v0.9.0 and makes the
supported read-model workloads operable under named deployment profiles. It
covers AWS identity qualification, pgwire TLS certificate rotation, tracing and
metrics, bounded process memory, and workload-specific Fargate qualification.
Open issues:

| Issue | Outcome |
| --- | --- |
| [#1753](https://github.com/cntryl/cassie/issues/1753) | Recovery is rehearsed on the release images |
| [#849](https://github.com/cntryl/cassie/issues/849), [#1751](https://github.com/cntryl/cassie/issues/1751), [#1752](https://github.com/cntryl/cassie/issues/1752) | Supported workloads, scale and sustained load are measured |
| [#1864](https://github.com/cntryl/cassie/issues/1864) | Correctness and speed against PostgreSQL are tracked by workload |
| [#1652](https://github.com/cntryl/cassie/issues/1652) | Process memory stays bounded in constrained cloud tasks |
| [#1614](https://github.com/cntryl/cassie/issues/1614) | Statement spans show phases, access path and memory, with metrics |
| [#2008](https://github.com/cntryl/cassie/issues/2008) | Scheduled benchmarks pass on `main` |
| [#1775](https://github.com/cntryl/cassie/issues/1775) | Index builds wait out a write stall |
| [#1761](https://github.com/cntryl/cassie/issues/1761) | Evidence to collect if the HTTPS reset recurs |
| [#1567](https://github.com/cntryl/cassie/issues/1567), [#1689](https://github.com/cntryl/cassie/issues/1689) | Checks that need a real AWS environment |

[#849](https://github.com/cntryl/cassie/issues/849) depends on the production evidence mapped
in [Production Readiness](production-readiness.md#remaining-deployment-evidence),
which records the required evidence and support limits.

## Deferred catalog compatibility

The selected extension-membership rows in `pg_depend` are tracked by
[#1273](https://github.com/cntryl/cassie/issues/1273). Their contract is in
[Catalog Support](catalog-support.md#extension-membership-dependencies-1273);
the implementation is covered by focused compatibility regressions, and the
catalog feature remains outside the replay milestone.

## Reworked and closed outside the release plan

These issues were retained as history, retitled as disposition records, and
closed as not planned. Their capabilities are absent and are not regressions.
Reopen a capability only when a concrete read-model workflow and finite
acceptance contract justify it.

| Issue | Disposition |
| --- | --- |
| #820 | Row locks and `SKIP LOCKED` claims describe a work-queue feature; Cassie's product contract does not select queue ownership. |
| #821 | The selected prepared-query, transaction, search-path, catalog, and error-recovery client workflows are complete. Broader settings, cursors, and reset behavior have no remaining named workflow. |
| #822 | Advisory locks and `LISTEN/NOTIFY` are not required by the selected projection, query, or retrieval workflows. |
| #823 | The selected projection DML and rebuild path is covered by v0.1.0. `MERGE` and joined mutation forms lack a named read-model workflow. |
| #838 | Temporary relations and session-local lifecycle have no selected migration or application workflow. |
| #846 | The selected COPY rebuild ingress and documented limited COPY output are complete; generic dump/restore and extra COPY forms have no selected workflow. |
| #905 | Range and multirange types have no selected read-model use case or active type contract. |
| #906 | XML values and SQL/XML functions have no selected read-model use case or active type contract. |
| #907 | Geometric types and functions have no selected read-model use case or active type contract. |
| #908 | Money values and arithmetic have no selected read-model use case or active type contract. |
| #959 | Closed as not planned on 2026-10-30. CI deadline tuning requires a workflow change, which is not authorized by the current repository direction. |

## Production qualification

Production readiness is the v1.0.0 product outcome, not a codebase-maintenance
phase. The former GitHub milestone #9 is retired; the active product milestone
is [#23 [300.000] - Production readiness and evidence](https://github.com/cntryl/cassie/milestone/23). Its acceptance issues and evidence are listed above and in
[Production Readiness](production-readiness.md).
