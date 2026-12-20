# Tier 3 application benchmark audit

The checked Sales, RBAC, and Accounting queries already cover all 14
PostgreSQL 19 comparison IDs. The application runner uses the same seed 42,
scale 1, data, schemas, indexes, SQL, and ordered answer oracle as the
comparison fixture. The local engine baseline is Cassie `b632267b` with the
published Midge 0.11.2 dependency.

## Which benchmarks to use

| Question | Tier 3 owner and useful controls |
| --- | --- |
| Does a whole SQL query do less work on the fixed application data? | `tier3_application_queries`. Keep all 14, including the two empty RBAC cases, balanced journal with no output, and the short heap scans. Use the untimed observation beside a normal timing run. |
| Does the change hold at a representative system scale? | Use the relevant 100k managed scenario. The vectorized join and skewed merge query exercise different join operators. Neither is a stand-in for the application typed star or RBAC index chain. The typed primitive and storage-mode owners guard heap, authoritative column and covering derived column transport. |
| Does it change an unrelated access path? | Keep the existing registered system controls for index reads, generated sources, full-text, vector, hybrid, graph, time series, startup and mixed load. Select the ones a patch can affect. Keep scale and saturation curves in Tier 5. |
| Does Cassie now meet the product target? | Run the existing matched Docker comparison after a candidate. The fixed target is at or below PostgreSQL 19 p50 and p95 on all 14 queries, pooled and in at least two of three trials. |

Start with the pinned application cases. Add a distinct managed system case
only when an identified optimization lacks a representative path and a
work-count or resource oracle. An application curve for larger chain fanout,
wider joins or different cardinalities belongs to the scaling tier.

Four existing managed controls passed smoke. The 100k vectorized join returned
50 rows, and the 100k column aggregate returned one row. The nullable heap
variants each recorded 391 typed batches and 100,000 numeric and Boolean
lanes, with 15,121 and 30,288 inputs selected. These were path and answer
checks.

The benchmark review compared adding new large query replicas with
observing the current pinned application queries. Jev selected the
untimed observation at 0.97. The probe records the plan and executed work
separately and labels its trace scope. The benchmark tests exercise
planned-only output, request isolation, and trace attribution.

## Local baseline

Three fresh processes each ran one first request, three warmups and 20
measured requests per query. A separate set of three fresh processes ran the
loopback simple protocol, interleaved with the embedded request on the
same database. All answers matched. Reported percentiles pool 60
measurements per query and client. The median uses the middle pair and p95
uses nearest rank. The minimum and maximum trial medians are in the CSV.
The wire and embedded figures are separate end-to-end measurements.

Results below are microseconds. The measurements use memory mode, a
256 MiB query budget, disabled SQL result caching, an Apple M5 Pro, and
Rust 1.100.0. Stable per-query counters and request release were checked
across the 60 embedded repetitions. Zero collection rows in the legacy
counter can coincide with a typed scan. Data reads count runtime storage
operations and some specialized index paths keep separate counters.

| Query | Embedded p50 | Embedded p95 | Loopback p50 | Loopback p95 |
| --- | ---: | ---: | ---: | ---: |
| `regional_quarter_rollup` | 512.2 | 569.1 | 659.5 | 744.0 |
| `monthly_sales_trend` | 317.3 | 375.5 | 454.2 | 495.2 |
| `regional_category_sales` | 171.8 | 190.6 | 298.1 | 328.0 |
| `quarter_fact_scan` | 78.2 | 82.8 | 190.7 | 218.4 |
| `effective_permissions` | 113.7 | 123.7 | 256.0 | 298.4 |
| `permission_granted` | 48.5 | 53.1 | 170.1 | 186.5 |
| `permission_ungranted` | 39.3 | 41.7 | 159.0 | 179.0 |
| `user_without_membership` | 32.6 | 38.0 | 150.8 | 160.6 |
| `users_with_permission` | 384.8 | 424.0 | 519.3 | 564.7 |
| `profit_and_loss` | 169.0 | 208.1 | 300.6 | 375.9 |
| `balance_sheet` | 351.5 | 420.4 | 491.8 | 549.2 |
| `cash_flow` | 317.7 | 358.0 | 459.4 | 494.2 |
| `unbalanced_journals` | 167.4 | 212.5 | 289.6 | 306.2 |
| `large_posting_totals` | 36.1 | 45.5 | 154.1 | 167.5 |

[Local baseline CSV](local-baseline.csv) · [Historical PostgreSQL 19 matrix](../postgresql-19-baseline-2026-12-19/README.md)

## Work observed for one checked request

Two independent warm observation runs matched all 14 answers and the
reported work. The observed request ran before a separate planned-only
EXPLAIN. These counts are from an untimed caller-thread trace and
instrumented runtime counters.

- The quarterly rollup and monthly trend carried 12,373 and 12,365 rows
  through 50 and 49 typed batches. The category query carried 468 rows
  through two batches, including the product dimension. Keep the category
  query as a control for the selective fact access path.
- The quarter fact scan completed one typed aggregate after 47
  batches and 12,000 lanes. Its legacy collection row counter remained
  zero. The three accounting joins each carried 3,142 rows in 14
  typed batches. The balanced-journal probe observed a typed grouped
  completion with no rows returned, and the posting-total probe
  observed a scalar completion. Both used nine batches covering 2,148
  rows.
- The reverse permission query planned a runtime join and executed an
  indexed join chain. It recorded 812 instrumented visits and 202 seeks.
  Both generic data-read counters were zero for that cursor path.
  Those counters and instrumented visits describe different work.

[Observed work by query](observed-work.csv)

## Where to reduce work

1. **Stop reading facts that cannot match.** The quarterly rollup and
   monthly trend reported 12,373 and 12,365 input rows across their
   scans. Each starts with a 12,000-row fact table. The quarter predicate
   matches 2,994 facts, while the monthly trend fixes one
   region with 1,449 facts. Compare the bounded date access and narrow
   typed scan in [#1849](https://github.com/cntryl/cassie/issues/1849).
   The work target is fewer entries and fact lanes visited, with the
   same dates, totals and bounded fallback. Use `quarter_fact_scan`
   and `large_posting_totals` as narrow aggregate controls.

   The first slice packs qualifying rows from a snapshot-validated, complete
   typed heap lane cache hit. The entire fact predicate must be a stored SQL
   integer column equal to an integer literal or a non-negated, non-symmetric
   inclusive `BETWEEN` with integer literal bounds. The fact lanes must be
   all-valid native integers. The operators are complete scalar and grouped
   star SUM and COUNT over direct integer inputs. Aggregate FILTER,
   DISTINCT, grouping subtotals and joined or dimension filters keep their
   ordinary execution. SQL still rechecks the predicate. Each page keeps
   source order and at most 256 retained positions. Cold, staged,
   unsupported and dense reads use ordinary paths. Existing index
   thresholds and planned EXPLAIN stay in force.

   Warm targets are 2,994 transported facts in 12 batches for
   `quarter_fact_scan` and 1,814 transported rows in at most eight batches
   for `monthly_sales_trend`, including 365 calendar rows. Both statements
   still examine 12,000 cached fact predicate positions. Check exact ordered
   answers and preserve indexed `regional_category_sales` and the other
   controls. Compare warm and cold costs separately. Composite suffix
   access and pushing calendar dates into the fact side of the quarterly
   rollup remain separate work under #1849.

2. **Remove duplicate join-output maps and unnecessary materialization.**
   The quarterly rollup's hash probe accounted for 26–31% of sampled
   frames in two embedded profiles. In `typed_batch::join::gather_output`,
   left and right lane positions are already calculated once per output
   batch. `Column::gather` and `Column::dictionary` each allocate and
   copy their own map and the latter classifies validity per column.
   Measure map allocations and copied entries with the existing
   probe and match cardinality. The work goal is one checked map per
   distinct position domain in an output batch, shared by the columns
   with that domain. Preserve nullable dictionaries,
   outer-join NULL extension, composed views, order and reservation
   lifetimes. Follow the sequence in the [typed batch contract](../../typed-batch-contract.md).

   The first slice shares one admitted position owner for direct left
   gather columns and one for all-matched right dictionaries. Right entry
   validity still belongs to its source column. Mixed or empty outer input
   and left Slice or Gather composition use their existing view rules. Add a
   private completion receipt to count output rows, matches, NULL extensions,
   retained map owners and copied entries for the observed request. An
   entry copy in this receipt is a duplicate from a prepared position
   vector into a retained owner. Initial position writes and temporary
   composition scratch have separate lifetimes and are outside this count.
   The warm monthly query targets 30 to 12 owners and 7,245 to zero copied
   entries at the same match and result cardinality. Check the other 13
   answers and report separate paired local latency and request-memory evidence.

   For the accounting reports, all three currently count 3,142 source rows
   and 14 storage calls. Before changing aggregate kernels, separate
   dimension join work from repeated CASE inputs and measure the open
   common-expression work against the current versions of those queries.
   [Current expression reuse PR](https://github.com/cntryl/cassie/pull/1945)

   [Tier 3 typed join map results](../tier3-join-maps-2026-12-20/README.md)

3. **Deliver the RBAC terminal result once.** `users_with_permission`
   has the largest historical p95 gap, 442.791 µs. It logged 202 seeks and
   405 right-side inputs for 194 final rows, peaking at 1,814,925 tracked
   bytes. The compact chain already memoizes expanded integer keys on
   the statement snapshot. It still builds owned terminal rows, then
   passes through ordering and generic DISTINCT. Check whether the
   completed chain can prove a unique terminal projection and share
   row delivery without repeating deduplication. Preserve DISTINCT
   for nonunique, fallback or otherwise unproved cases. Test the
   same five queries, including grant and both empty outcomes. Demand
   the same 194 ordered rows, at most the existing 202 seeks, and a
   lower peak on the reverse query.
   [Indexed traversal scope](https://github.com/cntryl/cassie/issues/1854)

   [Tier 3 indexed permission query results](../tier3-rbac-terminal-2026-12-20/README.md)

4. **Avoid statement work that buys nothing in the active mode.**
   With SQL result caching disabled, eligible reads can still build
   and reserve an execution-result cache key before the disabled
   bypass. Verify that the first and warm path can avoid those
   copies while preserving plan keys, cancellation and bypass reporting.
   The target is zero result-key constructions in disabled mode. The
   no-membership control took just two seeks and delivered no rows,
   making it a useful control for fixed statement cost. Measure feedback
   separately. Preserve its existing persisted semantics.
   [Feedback work](https://github.com/cntryl/cassie/issues/1856)

   [Tier 3 disabled result-cache key results](../tier3-disabled-result-key-2026-12-20/README.md)

The two embedded profile passes used 997 Hz and 197 Hz in separate loops
after timing. The historical parity matrix puts the largest absolute
p95 gaps at 443 µs for the reverse permission query, 346 µs for monthly
sales, and 297 µs for cash flow. Those correspond to reductions of about
44%, 40%, and 36% of the recorded Cassie p95, respectively. These targets
come from the historical Docker run. Treat the local profiles as leads. Where an allocator dominates the
leaf stack, the surrounding frame names alone do not apportion costs to
the caller algorithms. Use copied entries, admission peaks and paired
latency to validate any proposed elimination.

When comparing a runtime candidate, first repeat the unchanged binary to
estimate variation. Require the intended work counter to move, preserve
exact answers and resource cleanup, and repeat the latency comparison on
the affected queries plus their indicated controls. A useful first gate
is at least five of six alternating pairs in the target direction, a
paired median improvement of at least 5%, and improvement beyond twice
the median absolute deviation of the paired changes. Inspect p95 and
retain the same harness, fixtures, compiler settings and resource controls
for both arms.

The first runtime candidate is recorded in the
[Tier 3 cached fact selection report](../tier3-bounded-facts-2026-12-20/README.md).

## Validation

The observation runner is qualified at source `8e2fe6da`. Its three
regressions were written before implementation and passed in
`bench_diagnostics`. The independent benchmark checks exercised all 14
queries after warmup, all 14 without warmup, an exact single-query filter,
normal embedded and loopback timing, and a separate CPU profile. Invalid
and incompatible settings were rejected. All verified requests released
their accounted result memory.

An earlier workspace attempt crossed host sleep and failed two
cloud-cache-loss tests at lease and shutdown deadlines. The retry used a
sleep assertion scoped to the validation process.

The ordered retry passed the locked build, 18,199 workspace tests and
12 benchmark support tests, strict workspace Clippy, formatting, two
changed test-file policy checks and all 82 benchmark registrations.
The tracked test inventory still reports the same 27 pre-existing stale
documents as `b632267b`. Isolated regeneration and validation produced
identical output for the two revisions.
