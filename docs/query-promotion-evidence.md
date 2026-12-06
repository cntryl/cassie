# Query Qualification Evidence

This inventory maps Cassie's query families to an independently selected correctness baseline and
the evidence required to qualify its documented behavior. It prevents a benchmark,
an `EXPLAIN` assertion, or two implementations sharing the same derived state from being treated
as differential correctness evidence.

The canonical behavior and limits remain [Feature Support](feature-support.md). Existing focused
corruption, cancellation, and resource-limit tests remain authoritative; this inventory does not
require duplicating them in a generic harness.

## Evidence Rules

- Seeded cases record an explicit `u64` seed and bounded row count.
- The optimized and baseline paths receive the same logical rows in different insertion orders.
- A baseline must avoid the optimized derived state under test. An `EXPLAIN` label alone is not
  proof that it did so.
- Compare exact rows, value types, ordering, errors, transaction visibility, and fallback
  diagnostics. Approximate retrieval additionally compares recall against exact top-k.
- Pagination evidence concatenates every bounded page and compares it with the corresponding
  bounded full result. Empty results and ties are explicit cases.
- Controlled failures must leave no partial result, published success metric, worker permit, or
  accounted-memory reservation.

## Access-Path Inventory

| Family | Optimized path | Independent baseline | Current deterministic evidence | Remaining evidence gap / owner |
| --- | --- | --- | --- | --- |
| Scalar indexes | Primary, secondary, composite, covering, partial, or expression index | Same logical rows in a table without the index | `planner_controls::query_promotion_evidence` covers seeded boundary values, insertion-order permutation, page concatenation, empty results, and transaction overlays; scalar cancellation and memory checks remain in `query_scan_controls` | No remaining #11 evidence gap. Qualification still requires a feature-owner scope review; this evidence does not cover every scalar-index form by itself. |
| Full-text search | Persisted posting-block candidates with exact BM25 scoring | Labelled authoritative-row fallback | `search::fulltext_persisted_sql`, `fulltext_retrieval_corruption`, and full-text controls in `query_scan_controls` cover exact results, overlays, fallback, cancellation, and memory | No #11 evidence gap. Retain the focused evidence; do not duplicate it in the shared harness. |
| Exact vector search | Streaming bounded exact top-k | Exhaustive deterministic fixture ranking | `vector_embeddings::vector_query_stability` and exact-vector controls in `query_scan_controls` | No #11 evidence gap. |
| HNSW | Persisted graph candidates plus exact source-row reranking | Exact vector top-k over the same source rows | `vector_embeddings::hnsw_indexes`, `vector_query_stability`, and `query_scan_controls::vector_ann_concurrency` | Production-profile evidence is #24, not a cross-family correctness gap. |
| IVFFlat | Persisted probed-list candidates plus exact source-row reranking | Exact vector top-k over the same source rows | `vector_embeddings::ivfflat_indexes`, `ivfflat_completeness`, `vector_query_stability`, and ANN controls | Production-profile evidence is #25, not a cross-family correctness gap. |
| Hybrid retrieval | Persisted text/vector/structured candidate intersection and exact final scoring | Explicit exact fallback over authoritative source rows | `vector_embeddings::integration_sql_hybrid_query` plus retrieval-family controls in `query_scan_controls` | No #11 evidence gap. |
| Time-series indexes | Partition/bucket membership and ordered range reads for fixed-duration positive integer minute, hour, or day widths | Authoritative row scan with the same predicates and ordering | `domain_models::time_series_indexes`, `time_series_index_completeness`, and `specialized_query_controls` cover selection, the 15-minute/1-hour/1-day differential matrix, mutation/restart, corruption, fallback, cancellation, and bounded reads | #23 separately owns rollup and retention qualification. Calendar-aware buckets are unsupported. |
| Column-batch analytics | CBM1 summaries, encoded scans, late materialization, and filtered aggregates | Atomic authoritative-row fallback | `analytics::column_batch_*` and analytical controls in `query_scan_controls` cover exact values, nulls, pruning, corruption, mutation/restart, cancellation, and memory | No #11 evidence gap. Projection lifecycle is separately qualified under #28. |
| Graph traversal | Exact reads of mapped property-graph tables through `GRAPH_TABLE` | The independent graph oracle in `tests/support/graph_oracle` | `graph_table` and `graph_types` suites compare `GRAPH_TABLE` results with the oracle, including overlays, cancellation and memory limits; the legacy persisted-adjacency path and its `graph_resilience` evidence were removed in v0.6.0 | Qualification follows the [v0.6 graph contract](graph-v060-contract.md). |

## Relational and Execution Inventory

| Surface | Baseline / control | Current deterministic evidence | Remaining evidence gap / owner |
| --- | --- | --- | --- |
| Predicates and expressions | Hand-derived truth tables and exact parse/bind errors over the same typed inputs | `sql_queries::predicates::predicates` and `sql_queries::expressions::boolean_contexts` cover current predicate and contextual-Boolean behavior; expression and pgwire suites cover contextual use | #1742 qualifies the selected cross-context parse/bind/type/error matrix and records unsupported forms explicitly. |
| Ordering and set operations | Independent ordered rows or bag multiplicity for the same source rows | `sql_queries::ordering::semantics` and `sql_queries::set_operations::sets` cover selected NULL placement, pagination, and set multiplicities; JSONB semantic-key cases ran in PR #1184 | #1742 qualifies selected type/equality/error interactions and optimized/fallback equivalence; do not infer complete dialect coverage. |
| Joins | Fixed legal join shape over the same inputs | `sql_queries::relational_promotion_evidence` covers seeded inner equi-join equivalence with a filtered cross-join rewrite and reversed insertion; planner and executor suites cover supported join kinds, legality, cancellation, and memory | No remaining #11 gap for the selected subset. Adaptive switching remains #12; broader selected-join qualification is tracked by [#1742](https://github.com/cntryl/cassie/issues/1742). |
| Subqueries and CTEs | Equivalent supported join, aggregate, or direct-query form where semantics permit | `sql_queries::relational_promotion_evidence` covers a seeded non-recursive CTE/direct-query rewrite under reversed insertion; SQL and planner suites cover correlated, lateral, and recursive cases | No remaining #11 gap where an independent rewrite exists. Broader selected-subquery/CTE qualification is tracked by [#1742](https://github.com/cntryl/cassie/issues/1742); unsupported rewrites are not inferred. |
| Window functions | Independently grouped/ordered expected rows for the documented bounded frame | `sql_queries::relational_promotion_evidence` compares seeded ranking with an independent Rust baseline across ties, null ordering, partitions, and reversed insertion; SQL/executor suites retain broader function/frame coverage | No remaining #11 gap for the selected ranking subset. Broader qualification of the documented function and frame envelope is tracked by [#1742](https://github.com/cntryl/cassie/issues/1742). |
| Aggregation | Independently reduced (count/sum/min/max) expected rows over the same grouped facts | `sql_queries::relational_promotion_evidence` compares seeded `GROUP BY` aggregates (nulls, ties, an empty group) against an independent Rust reduction under forward and reversed insertion order | No remaining #11 gap for `count`/`sum`/`min`/`max`. `avg` and `HAVING` retain their existing focused suite coverage; the #260/#262 SUM/COUNT/MIN/MAX result-type regressions justify keeping it. Broader aggregate/type/null/order qualification is tracked by [#1742](https://github.com/cntryl/cassie/issues/1742). |
| Types and casts | Exact expected value or exact rejection at each type's documented representable range | `sql_queries::type_cast_promotion_evidence` covers `SMALLINT`/`INT`/`BIGINT` overflow boundaries on both ends, `FLOAT` non-finite rejection, `BOOLEAN` synonyms, `CHAR`/`VARCHAR` length rejection, `UUID`/`BYTEA` validation, `TIMESTAMP` offset canonicalization, and `NULL` passthrough, each with a matching invalid-input rejection case; `types::temporal` unit tests and `sql_mutations::integration_sql_insert_values` cover the shared temporal parser on write and cast | No remaining #11 gap for the covered cast targets. `ARRAY`/`VECTOR`/`JSON` casts and array-element coercion remain outside this row; broader type/cast qualification is tracked by [#1742](https://github.com/cntryl/cassie/issues/1742). |
| DML and transactions | Pre/post authoritative reads from isolated sessions | Catalog, SQL, and transaction suites cover commit, rollback, savepoints, conflicts, and read-your-writes | Cross-family overlay cases are evidence inputs, not blanket DML qualification. Any remaining DML qualification is separately scoped. |
| Tables and constraints | Pre/post authoritative reads proving a violated constraint never persists | `sql_mutations::integration_sql_constraints` (20+ tests) covers unique, check, foreign-key cascade/restrict/set-null, not-null, defaults, concurrent-conflict arbitration, restart hydration, and idempotent `DROP CONSTRAINT` | Enforcement is boolean rather than an alternate access path, so the seeded-differential template does not apply; existing functional coverage is the evidence. Broader qualification is tracked by [#1742](https://github.com/cntryl/cassie/issues/1742). |
| User functions | Declared volatility controls plan-cache and expression-index eligibility | `planner_controls` covers immutable-function caching, volatile-function cache/index bypass, and cache invalidation on function recreation; `sql_queries` and `parser_types` cover arity/type rejection and pgwire execution | Scalar UDF computation has no alternate access path to differential-test against; existing functional coverage is the evidence. Broader qualification is tracked by [#1742](https://github.com/cntryl/cassie/issues/1742). |
| Plan cache | Correct result after cache invalidation, not cache-hit vs. fresh-plan equality | `planner_controls` covers DDL-triggered invalidation and schema-epoch mismatch rejection; `runtime::query_cache` unit tests cover TTL fallback and malformed-entry rejection | The load-bearing risk (a stale cached plan producing wrong results) is covered; a direct cache-hit-vs-fresh-plan result-equality assertion would strengthen but is not required to close this row. |
| Execution-result cache | Correct result after invalidation, not cache-hit vs. fresh-execution equality | `planner_controls::should_invalidate_cached_execution_result_after_write` is the load-bearing correctness test; `bench_operations` covers cross-tenant contamination rejection and scoping | Every differential/correctness suite in `query_scan_controls` explicitly disables this cache to avoid interference, so its own correctness is intentionally tested narrowly around invalidation rather than broadly; that is adequate for this row. |
| Cost planning | Deterministic fallback order when statistics are missing or tied | `planner_controls::should_use_deterministic_fallback_order_when_statistics_are_missing` and `analytics::read_model_bounded_join_selection` (9 tests) cover the decision layer with deterministic fixtures; `integration_sql_join_plans`'s `EXPLAIN`-label assertions are not independent proof per the Evidence Rules above, but whichever join strategy is selected inherits its result-correctness from the Joins row in this table | No remaining #11 gap: the decision logic is deterministically tested and the executed result is independently proven by the Joins row. Broader selected cost-plan qualification is tracked by [#1742](https://github.com/cntryl/cassie/issues/1742). |
| Verification and repair | Same as Projection lifecycle (#28); this row and that one describe one mechanism | `analytics::projection_repair` and `analytics::projection_verification` (14+ tests) plus `bench_operations` repair-evidence tests | Not a distinct surface: general (non-projection) index verification/repair does not exist in Cassie today. This row should be read as a cross-link to Projection lifecycle, not a separate qualification target. |
| Projection lifecycle | Authoritative source query plus version/checkpoint state | Analytics projection, interruption, replay, comparison, repair, metrics, and bounded-resource suites plus retained native-disk 100k refresh, replay, full verification, and hash-repair owners | Evidence retained by #28 for the documented local lifecycle; the CBM1 contract is not reopened by #11. |
| Selected adaptive scalar reads and join switching | Fixed-plan execution with adaptive controls disabled (the selected adaptive surface is opt-in) | `metrics_adaptive` compares the named profiles over identical semantic fixtures, covers switch decisions/failures and restart rollback, and main CI retains the same-commit profile artifact | The selected subset is feedback-informed scalar reads plus vectorized-to-merge inner/left equi-join switching. Candidate expansion, other switch pairs, automatic profile selection, and default enablement retain separate qualification requirements. |
| Pull execution, controls, and parallelism | Single-worker bounded execution of the same plan where supported | Executor and `query_scan_controls` suites cover early stop, deterministic merge, deadlines, cancellation, workers, and memory | Add a #11 case only when the selected family lacks exact cross-mode result evidence; do not duplicate resource-control tests. |

## Current Shared Fixture

`tests/support/query_evidence.rs` owns the bounded scalar-index differential fixture. Its explicit
seed generates nulls, zero, negatives, duplicates, and ties. The row and indexed stores receive
opposite insertion orders; a transaction overlay is applied to both; every three-row page is
concatenated and compared with the ordered full result; and an empty-result predicate is checked.

Reusable generators, environment guards, and assertions belong under `tests/support/`. Family
tests remain in their existing flat subsystem suite so Cargo integration-test discovery and
ownership stay clear.

## Finite Typed-Execution Target

[Query Engine Target 1](query-engine-target.md) and its
[ownership ledger](query-engine-invariant-ownership.md) retain this inventory's
independent family oracles. The common typed-column operator pipeline is Planned,
not implied by current CBM1 codecs or batched scalar rows. The finite scalar,
row-valued, IN, ANY and ALL subquery subset is implemented; the broader selected
relational profile, including physical-path equivalence and deterministic
boundaries, is tracked by [#1742](https://github.com/cntryl/cassie/issues/1742).
Implemented table/predicate/lateral/correlated forms retain their documented
behavior and evidence limits.

Reuse current family corruption, cancellation, memory and lifecycle evidence.
Add only concrete gaps across the selected native type/kernel boundaries and
record bags/order, descriptors, NULLs, errors, visibility, side effects and final
path diagnostics. ANN recall is not an exact relational oracle. Per-child
completion and feature qualification remain separate explicit reviews.

The active closeout [#1742](https://github.com/cntryl/cassie/issues/1742) consolidates [#1744](https://github.com/cntryl/cassie/issues/1744) (parser, binder and
paths), [#1745](https://github.com/cntryl/cassie/issues/1745) (row types and descriptors), [#1746](https://github.com/cntryl/cassie/issues/1746) (JSONB recursive
and indexed keys) and [#1747](https://github.com/cntryl/cassie/issues/1747) (patterns). Attach each executed case to a
frozen Cassie revision and record the exact command, oracle, observed result
and disposition. Record reproducible mismatches in their own issues.

## Mixed numeric COALESCE boundary

The precision-boundary correction and its scoped/wire witnesses are recorded in
[COALESCE promotion evidence](coalesce-promotion-evidence.md), owned by
[#850](https://github.com/cntryl/cassie/issues/850). The original seeded relational
fixtures use narrower values and do not establish this mixed BIGINT/FLOAT
contract near `2^53`. The new focused witnesses supplement that evidence without claiming complete
selected-profile qualification; the current review is tracked under
[#1742](https://github.com/cntryl/cassie/issues/1742). Historical #761 and #848
were closed as deferred/not completed. The separate #794 nested-argument and #802
conditional-consumer integration boundaries remain explicit in the linked record.
