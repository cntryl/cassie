# Module Organization

Cassie keeps module boundaries small so feature work can be reviewed and tested surgically.

For a diagrammed map of the current module, execution, storage, runtime, and operational surfaces, see [Architecture Diagrams](architecture-diagrams.md).

## Workspace crates

The server composes the engine with the PostgreSQL wire and administrative
REST transports. Engine subsystems import their contracts directly from the
owning workspace packages.

| Crate | Current responsibilities |
| --- | --- |
| [`cassie-core`](../crates/cassie-core/src/lib.rs) | Shared values, catalog declarations, request cancellation and memory reservations |
| [`cassie-sql`](../crates/cassie-sql/src/lib.rs) | Generic AST, SQL syntax and parsing |
| [`cassie-storage`](../crates/cassie-storage/src/lib.rs) | Concrete Midge adapter, transactions, codecs and storage snapshots |
| [`cassie-search`](../crates/cassie-search/src/lib.rs) | Lexical analysis, tokenization, BM25 and inverted indexes |
| [`cassie-vector`](../crates/cassie-vector/src/lib.rs) | Vector metrics, normalization, HNSW and IVFFlat data structures |
| [`cassie-embeddings`](../crates/cassie-embeddings/src/lib.rs) | Embedding providers and request controls |
| [`cassie-runtime`](../crates/cassie-runtime/src/lib.rs) | Shared execution layer below every subsystem: the query error and its SQLSTATE mapping, query execution controls (deadlines, cancellation, memory admission, test boundaries), memory helpers, statement counters, cache keys, SQL result cache and observation lifetimes, diagnostic fields, column metadata and owned query results |
| [`cassie-catalog`](../crates/cassie-catalog/src/lib.rs) | Stored metadata maps and their synchronization, lookup scope, field and collection schemas, object names, built-in identities, user-defined types, revisions, derived metadata caching, snapshot record accounting and scoped map operations |
| [`cassie-expressions`](../crates/cassie-expressions/src/lib.rs) | Scalar math and overload selection, LIKE and ILIKE matching, encoding names, JSON key uniqueness and interval template validation |
| [`cassie-binder`](../crates/cassie-binder/src/lib.rs) | Binding context, alias resolution, conditional type selection and result coercion |
| [`cassie-planner`](../crates/cassie-planner/src/lib.rs) | Generic SQL AST-backed logical plan and command records, plan construction, CTE dependency closure, inner join ordering, crossing equalities and join diagnostics |
| [`cassie-executor`](../crates/cassie-executor/src/lib.rs) | Typed row and column scan eligibility, proven-row layouts, direct value conversion, TABLESAMPLE selection, validity bitmaps and selected integer lane iteration |
| [`cassie-mutations`](../crates/cassie-mutations/src/lib.rs) | INSERT identity rules, typed payloads, EXCLUDED arguments and conflict decisions |
| [`cassie-ddl`](../crates/cassie-ddl/src/lib.rs) | Constraint naming and lifecycle, foreign-key dependency and rewrite rules, and stored SQL rewrites |
| [`cassie-maintenance`](../crates/cassie-maintenance/src/lib.rs) | Rollup SQL, stored output mapping, incremental refresh decisions, bounded group accounting, integer aggregation and retention scheduling |
| [`cassie-engine`](../crates/cassie-engine/src/lib.rs) | Sessions, authorization, statement routing, transaction boundaries and publication, plus the remaining database-dependent implementations described below |
| [`cassie-server`](../crates/cassie-server/src/lib.rs) | PostgreSQL wire transport, administrative REST and the cassie binary |
| [`cassie-e2e`](../crates/cassie-e2e/Cargo.toml) | Integration suites and subsystem benchmarks |

### Engine extraction boundaries

The [workspace dependency test](../crates/cassie-e2e/tests/compatibility/workspace.rs)
enforces the layering below. The eight subsystems, the runtime and storage
must remain independent of the engine, server and integration harness.

- **Shared layers.** `cassie-core` holds values and types. `cassie-sql` holds
  syntax. `cassie-runtime` is the shared execution layer: it owns the query
  error, diagnostics, execution controls, memory accounting and result
  builders, and depends only on `cassie-core`. It must stay independent of SQL,
  vector, search, embedding and storage crates. `cassie-storage` is the single
  Midge adapter and stays below every subsystem.
- **Read pipeline.** Each subsystem may depend only on the subsystems listed:

  | Subsystem | May depend on |
  |---|---|
  | `cassie-catalog` | none |
  | `cassie-expressions` | catalog |
  | `cassie-binder` | catalog, expressions |
  | `cassie-planner` | binder, catalog, expressions |
  | `cassie-executor` | planner, expressions, catalog |

  Value semantics and the built-in function registry belong to expressions, so
  the binder, evaluator and executor share one definition.
- **Effects beside the pipeline.** `cassie-mutations` and `cassie-maintenance`
  may depend on catalog and expressions. `cassie-ddl` may depend on binder and
  catalog. None of them depends on the executor: the engine supplies their
  source rows through narrow inputs and keeps transactions and publication.
- **Storage access.** Among the subsystems only the executor may reach
  `cassie-storage`. The catalog uses `cassie-sql` for index metadata and
  `cassie-vector` for retained vector index records.

The engine, server and E2E fixture library depend directly on the catalog,
runtime and storage crates.
The E2E package enables storage test hooks only for development targets.

The executor matches exact stored field names and maps them into schema order
and returns unsupported carriers for general conversion. The engine opens
native readers, admits memory and checks cancellation. It evaluates sample
expressions and supplies the hash used for row and block selection.

Maintenance selects the rollup refresh path and retention window from
explicit inputs. The engine reads catalog and storage state, reserves memory,
acquires write gates, performs native scans and publishes the resulting changes.

The DDL and mutation crates use core values and SQL declarations directly.
Neither depends on storage. The engine reads the live catalog, authorizes
operations and publishes changes through Midge. It also owns SQL conversion,
memory admission, conflict lookup and execution of the selected write.

CI runs all crate tests on x86_64 and both E2E suites on x86_64 and ARM64.
One additional ARM64 job exercises platform detection, storage compatibility
and vector instructions in `cassie-bench-support`, `cassie-storage` and
`cassie-vector`. Local `cargo test --locked` runs include all nine extracted crates.

The extraction is in progress. The engine still owns catalog maps, snapshot
capture, typed query errors and installation of controls on native reads and
publication. It still binds SQL, builds physical plans, evaluates row expressions
and runs the database-dependent read, write, DDL and maintenance paths.

The [runtime request state](../crates/cassie-runtime/src/request.rs) tracks
cancellation, deadline checks, partial EXPLAIN progress and temporal settings.
The engine supplies interruption checks, memory, temporal context and built-in
array identity to the [result builder](../crates/cassie-runtime/src/result.rs).
A finished result retains the payload and its memory reservation. A different
request must admit its view before a cache hit exposes the rows. Requests
sharing a memory pool charge the payload once to the pool and separately
against each request's own limit.

The [result cache](../crates/cassie-runtime/src/cache/execution_result.rs)
owns its keys, leases and eviction order. It checks current data and schema
epochs under the cache lock. Shared memory pressure can reclaim the cache
while another request admits a pinned result. The engine selects settings,
installs the pressure callback, records metrics and retains physical plans.

The [binder](../crates/cassie-binder/src/lib.rs) maps alias fields in source
order and resolves local references before consulting outer scopes. Conditional
coercion asks the engine for expression types only after selecting a supported
function and checking for a previously installed COALESCE anchor. The engine
still supplies catalog lookups, nested statement traversal and diagnostics.

The engine passes a borrowed [lookup scope](../crates/cassie-catalog/src/lib.rs)
from the binding context to object resolution. The engine checks schema access.
The catalog crate owns every stored metadata map in
[catalog state](../crates/cassie-catalog/src/state.rs): databases, relations,
namespaces, schemas and projections, plus the
[stored-object maps](../crates/cassie-catalog/src/state/objects.rs) for
constraints, indexes, routines, types, views, roles, sequences, rollups,
retention, vector indexes, statistics, reports, comments and grants. State
decides which maps a snapshot detaches, forks or shares. The engine names maps
when it scopes and publishes a transaction and keeps the publication guard. The catalog crate resolves
[user-defined types](../crates/cassie-catalog/src/user_types.rs) across enums,
composites, domains and table rows. It also measures retained heap capacity
and checks exact equality of [snapshot records](../crates/cassie-catalog/src/snapshot.rs).
[Scoped map operations](../crates/cassie-catalog/src/snapshot/maps.rs)
filter database names, compare definitions independently of live sequence
cursors and measure deltas before copying. The engine admits the full delta,
supplies interruption checks and measures attached SQL expressions.
The catalog crate tracks
[publication and binding revisions](../crates/cassie-catalog/src/revisions.rs)
for each set of maps. A detached snapshot starts with an empty cache even if
it shares the same binding revision. Maintenance alone preserves cached query indexes
and non-null fields.

[Scalar math](../crates/cassie-expressions/src/math.rs) selects overloads
using the SQL registry. The engine admits the numeric power workspace, retains
the result and maps errors to query diagnostics.

The [join optimizer](../crates/cassie-planner/src/optimizer.rs) costs and
orders eligible inner joins using supplied cardinality statistics. The engine
provides bound qualifiers for crossing equalities and keeps the residual filter.
The planner constructs generic logical plans from SQL statements. The engine
specializes their AST attachment, maps planner errors to query diagnostics, and
retains catalog-dependent reserved-identity rewrites.
The planner walks generic SQL syntax using the caller's interruption checks
and reservations. The returned CTE mask retains its charge. The engine supplies
the bound plan fields and performs materialization. A captured read receives
fresh executor and predicate caches while retaining the statement's counters
and EXPLAIN observer. The engine keeps the native snapshot and transaction
overlay together for the lifetime of that read.

## Targets

- Source files should stay under 1,000 lines.
- Test files should stay under 1,000 lines and cover one behavior family.
- Legacy files over 1,000 lines need a written reason and a concrete split plan before related feature work grows them.
- Tests should live in subsystem-specific integration files with shared helpers under `tests/support/`.
- These targets are engineering guardrails enforced through review, focused refactors, and the audit command in `AGENTS.md`; they are not automated layout gates.

## Executor

`src/executor/mod.rs` is the public facade. Keep public exports there and keep execution internals under `src/executor/execution/`. Split by behavior family: dispatch and plan inspection, source production, DML/schema command execution, access-path implementations, scoring, aggregation, windows, and result assembly.

Access-path selection must stay open/closed: add a focused executor function and register it in the ordered registry instead of growing inline chains in entrypoints.

## App

`src/app/mod.rs` is the application facade. It owns reexports and module wiring only; state, session behavior, error mapping, plan/cache provenance, and catalog hydration live in focused modules:

- `app/state.rs`: `Cassie` and runtime config state.
- `app/session.rs`: `CassieSession` and transaction staging.
- `app/access.rs`: authenticated session statement authorization.
- `app/error.rs`: `CassieError`, unsupported SQL mapping, and conversion impls.
- `app/cache.rs`: cache keys, normalized vector cache entries, plan-cache provenance, and app-local time helpers.
- `app/hydration.rs`: catalog, role, cardinality, and runtime-feedback hydration.

Lifecycle, query, document, vector, role, diagnostics, replay, snapshot, transaction, and operational methods stay in focused service modules and extend `Cassie` through focused impl blocks.

## Midge Adapter

The [concrete Midge adapter](../crates/cassie-storage/src/adapter/mod.rs)
lives in `cassie-storage`. Consumers import it and the
[column batch codec](../crates/cassie-storage/src/column_batch_format_v1.rs)
directly. The [engine hooks](../crates/cassie-engine/src/midge/adapter.rs)
connect publication controls, value conversion and application errors to
storage. The engine pairs each statement read with its transaction overlay.
Midge remains the only storage layer.

Within `crates/cassie-storage/src/` the adapter splits these responsibilities.

- `adapter/core.rs`: `Midge` construction, family bootstrap, storage layout readiness, and layout compatibility checks.
- `adapter/transactions.rs`: family transaction helpers and column-family lookup.
- `adapter/raw_ops.rs`: raw get and scan operations used by diagnostics, runtime caches, and capacity inspection.
- Existing domain modules under `adapter/` own schema, documents, metadata, indexes, projections, repair, verification, operational records, and capacity behavior.

Persisted keys must continue to flow through `adapter/key_encoding.rs`; storage format changes require an explicit migration plan before implementation.

## SQL

Keep parser, binder, AST, and function metadata separate. When parser or binder files grow, split by statement family rather than by syntax token.

Storage-adjacent acceleration such as column batches belongs in focused `cassie-storage` modules and must keep Midge as the direct storage layer. Do not add another storage abstraction for analytical overlays.

Projection verification and consistency workflows should stay split by ownership: app-level manifest/export comparison logic in `src/app/consistency.rs`, serializable manifest/report metadata in `src/catalog/consistency.rs`, catalog view rows in `src/catalog/virtual_views_consistency.rs`, and Midge persistence beside the existing metadata adapter methods.

## Tests

Integration tests should be named for the subsystem under test. Prefer adding a new focused test file over extending an already-large file.

Use the file-size audit from `AGENTS.md` before starting broad feature work.
