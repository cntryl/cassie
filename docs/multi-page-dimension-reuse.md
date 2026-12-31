# Faster conditional sums and dimension reuse

## Experiment results

The direct execution experiment in [PR #2687](https://github.com/cntryl/cassie/pull/2687)
combines selected dimension pages from borrowed cells and reads eligible
integer hash keys directly. On `32cb18f3a`, six paired Docker runs showed
cash flow p50 down 4.8% with 978 journals and 6.8% with 3,864 journals.
The larger ledger cleared the 5% threshold. The standard ledger was faster
in every pair and fell just short of that threshold. Across all 14 queries
the geometric mean of the paired p50 changes was −0.83%.

Each of the three accounting reports still reads 978 journal rows on a
warm standard fixture. The two calendar queries read 365 rows each. The
cache estimate below predates direct assembly. A new experiment must
measure the remaining cost of reading and converting these inputs.

[PR #2686](https://github.com/cntryl/cassie/pull/2686) implements shared
integer inputs for eligible scalar aggregate lists of up to 16 entries.
The [typed batch contract](typed-batch-contract.md#bound-native-expressions-and-the-kernel-direction-1864)
defines the supported expressions. Dimension reuse remains a separate proposal.

In six Docker pairs on `a85382331` against the pre-change source, the
balance sheet took 6.9% less time at p50 and 3.0% less at p95 by median
paired change. It was faster in all six pairs at both percentiles.
At scale 4 with 3,864 journals, the median paired p50 fell 9.0%.
Profit and loss and cash flow improved by 1.4% and 2.2% at p50 on the
standard fixture. Neither cleared the 5% threshold. Other development
work ran on the host during parts of the comparison.

The full PostgreSQL 19 run matched all 760 corpus cells and 14 workload
answers. None of the 14 queries met the timing requirement. The proposed
cache savings below remain unmeasured and should be re-estimated against
the new build before any implementation.

## First experiment on growing ledgers

Prepare the scalar aggregate list once per statement and share repeated
inputs within each batch. This targets work that grows with the number of
matching postings, including when a journal exceeds the proposed cache limit.
Measure it independently of [dimension reuse](#bounded-dimension-reuse).

### What PostgreSQL does

On the PostgreSQL 19.0 Docker fixture, all 126 warm `EXPLAIN (ANALYZE,
BUFFERS, VERBOSE, TIMING OFF, FORMAT JSON)` executions across the 14 queries
had zero shared block reads and zero temporary writes. JIT was off. Each
report scanned 2,148 postings and built two hash tables in one batch each.
The [planner](https://www.postgresql.org/docs/19/planner-optimizer.html)
chose different inputs for those tables.

| Report | First hash | Second hash | Rows reaching the sums |
| --- | --- | --- | ---: |
| Profit and loss | 245 journal IDs via date index, 17 KiB | 7 accounts, 9 KiB | 149 |
| Balance sheet | 734 journal IDs via scan, 34 KiB | 16 accounts, 9 KiB | 1,612 |
| Cash flow | 2 cash accounts, 9 KiB | 966 matching postings, 50 KiB | 725 |

The table follows the flow of postings. On cash flow, the second hash
retained only journal ID, debit and credit. The journal scan probed it.
PostgreSQL's [aggregate executor](https://github.com/postgres/postgres/blob/REL_19_STABLE/src/backend/executor/nodeAgg.c#L229-L237)
prepares one expression per phase for argument evaluation and aggregate
updates. This alone does not guarantee common arithmetic runs only once.

In six fresh Cassie trials, reversing the written joins moved median paired
p50 by +1.55%, −0.40% and +0.65% respectively. Repeating unchanged SQL
moved it by +2.36%, −0.57% and +1.82%. This tests SQL order only. Both wider
single-table layouts with the joins done in advance were slower in all six
trials, even with integer codes. These were local diagnostics with five
warmups and 100 shuffled requests per variant per trial. All 9,000 measured
answers matched and none hit the result cache.

### How much work repeats

Count a subtraction only on rows that demand it, including the unconditional
total. Count opposite subtraction directions separately to preserve overflow
behavior. These are logical input counts from the fixture, independent of
the number of instructions the existing vector kernels execute.

| Report | Subtractions requested | Unique per row and direction, summed | Avoidable repeats |
| --- | ---: | ---: | ---: |
| Profit and loss | 298 | 248 | 50 (17%) |
| Balance sheet | 3,741 | 2,274 | 1,467 (39%) |
| Cash flow | 1,402 | 725 | 677 (48%) |

For example, 483 opening rows and 194 classified activity rows also
contribute to the 725-row closing total. In three paired Docker trials,
moving from one total to the full report widened the Cassie–PostgreSQL
p50 gap by a median 59, 175 and 182 µs respectively. This includes output
and other expression costs. Neither measure predicts a latency reduction.

### How to test it

1. Follow [#1864](https://github.com/cntryl/cassie/issues/1864) and the
   [typed batch contract](typed-batch-contract.md#bound-native-expressions-and-the-kernel-direction-1864).
   At the [scalar loop](../crates/cassie-engine/src/executor/execution/aggregate_exec/typed/star.rs#L669),
   identify repeated, deterministic typed inputs once. Bind batch-dependent
   dictionaries and selections for the current batch. Keep existing chunk
   and dictionary kernels. Leave unrelated inputs on their existing paths.
2. Retain aggregate order. Store a value, validity and a computed bit per
   requested row only when a consumer first needs it. Preserve lazy boolean,
   CASE and FILTER evaluation, first error, cancellation and duplicate
   matches. A three-row probe on both engines returned 5 and 7 for two
   guarded sums over 10/2 and 21/3. Evaluating the excluded 3/0 raised
   SQLSTATE `22012`. Admit scratch before evaluation, decline without replay
   and release before DISTINCT or volatile work.
3. Prove reuse with evaluation counters. Compare instructions and memory
   for repeated, unrelated, dictionary and flat inputs against the existing
   paths. [#1945](https://github.com/cntryl/cassie/pull/1945) found a
   slowdown on distinct inputs with general memoization. Require the paired
   timing checks from [qualification](#qualification-before-rollout) on the
   original 14 queries. Check the same answers with journals above 1,024
   rows and across writes before choosing a runtime change.

## Bounded dimension reuse

Design proposal for [#1875](https://github.com/cntryl/cassie/issues/1875) on
`dafdfef83`. For a repeated read, keep one unfiltered batch of up to 1,024 rows.
Build it once from storage pages of at most 256 rows. This skips both
the scan and the step that combines pages on the next eligible query.
The proposed limit is one existing executor batch. It covers the 365-row
calendar and the 978-row journal in the benchmark. A journal with 47 more
rows would exceed it. Measure the 1,025-row case and larger ledgers before
extending the design to a growing production workload.

### Why this change

With result caching off, ten warm requests per query on the Docker build
produced 140 plan-cache hits.
The source tree of the measured image `e08f6f77c` matches `dafdfef83`.

| Queries | Dimension rows read per request | Warm target on a stable version |
| --- | ---: | ---: |
| `profit_and_loss`, `balance_sheet`, `cash_flow` | 978 each | 0 each |
| `regional_quarter_rollup`, `monthly_sales_trend` | 365 each | 0 each |
| Remaining nine controls | 0 | 0 |

The three ledger reports together reread 2,934 journal rows per pass.
Each report still scans facts, evaluates its filters, builds hash
tables and computes the result. The key includes the exact projected schema, so
a report that also reads `cash_activity` can need a separate fill.

[The loader](../crates/cassie-engine/src/executor/execution/aggregate_exec/typed/star.rs#L812)
only inserts on the first nonempty page when exhaustion is already known.
[A full storage page](../crates/cassie-storage/src/adapter/streaming_scans/typed_lanes.rs#L241)
requires a further read to prove EOF. That is why 255 rows hit, while
256, 257, 512, 513, 978 and 1,024 rows all missed on their second read.
[Preparing the cursor](../crates/cassie-storage/src/adapter/streaming_scans/cached_lanes.rs#L81)
also switches off raw lane caching for that scan.

After filtering, `star::concat` converts surviving cells back through
owned values. In the earlier embedded CPU profiles on `79b7ad09f`,
reading the dimension and concatenating it accounted for 14 and 31 of
187 samples for cash flow, 20 and 27 of 280 for the balance sheet, and
22 and 20 of 169 for profit and loss. These sampled stacks identify work
to remove. Replaying cached pages would still pay for concatenation on hits.

### Estimated return

Plan for **5–15% lower warm p50** on the accounting reports, with 10% as a
working estimate. The table applies this range to the measured Docker p50s.
These are estimates for repeated reads between writes. The benchmark
has yet to run against an implementation.

| Query | Cassie p50 | PostgreSQL 19 p50 | Possible saving | P50 at 10% saving |
| --- | ---: | ---: | ---: | ---: |
| `profit_and_loss` | 683 µs | 395 µs | 34–102 µs | 614 µs |
| `balance_sheet` | 1,068 µs | 655 µs | 53–160 µs | 961 µs |
| `cash_flow` | 954 µs | 511 µs | 48–143 µs | 858 µs |

With one execution of each of the 14 queries, the three reports represent
2.704 ms of the 9.598 ms sum of baseline p50s. Their estimated savings alone
are 135–406 µs per pass, or 1.4–4.2% of that sum. Actual traffic weights,
invalidation frequency and tail latency need separate measurements.

A local boundary experiment held 254 matching facts and the answers fixed,
varying only the dimension cardinality and table name. Each of six fresh
Cassie containers ran five warmups per variant, an untimed cache check and
100 shuffled, checked requests per variant. The date query summed the facts
before a date cutoff. A second query also evaluated a text CASE. All 6,000
timed requests hit the plan cache and had zero result hits.

| Dimension change | Date join, median p50 increase | Date plus text, median p50 increase |
| --- | ---: | ---: |
| 254 → 255, both cached | 7 µs | −11 µs |
| 255 → 256, first cache miss on repeated reads | 59 µs | 84 µs |
| 256 → 257, first row on page two | 37 µs | 54 µs |

The cached 255-row case beat 257 rows in all six pairs, by a median
10.8% for the date join and 15.6% for date plus text. The additional
rows also affect hash construction. Use the real workload for the
release decision. Matching PostgreSQL at p50 would require reductions of
42% for profit and loss, 39% for the balance sheet and 46% for cash flow.

### Read and publication rules

Use Cassie's existing [finished inputs](../crates/cassie-engine/src/runtime/finished_inputs.rs)
and the published Midge 0.11.2 interfaces. The extension is private to
typed heap dimensions. Use the existing [#2097](https://github.com/cntryl/cassie/issues/2097)
snapshot rules and the already implemented typed integer, DATE and TEXT
carriers from [#1870](https://github.com/cntryl/cassie/issues/1870). That issue
remains open for broader coverage. Ordinary heap scans and their separate
diagnostic experiment keep their respective admission policies.

1. **Prove eligibility.** Recheck permissions on every statement. On a
   fresh, unpruned heap cursor use `can_retain_inputs` and
   `prepare_finished_input`. Match database family, physical relation,
   schema revision, snapshot-visible table version and exact ordered
   column names and types. Require the current pool. Staged changes,
   unsupported snapshots, handoff, cloud and missing proofs take the
   ordinary path. Keep the existing small dimension path. Initially admit
   compact inputs with integer, DATE and TEXT columns and either no
   dimension filter or simple native integer or DATE comparisons to
   unambiguous, matching-width integer literals or canonical DATE
   literals. Allow inclusive ranges and conjunctions within those rules.
   Derive a flag permitting compact entries **before lookup**. Reject
   volatile, session-dependent, ambiguous, fallible and scalar fallback predicates
   for this extension. Other predicates retain their original
   page boundaries, evaluation order and error behavior.
2. **Hit.** Admit exposure to the complete entry before evaluation.
   On optional admission refusal, scan the untouched cursor once.
   Apply the headroom rule below. Require a single complete batch.
   Qualify names and apply the current
   predicate once to the unfiltered input. Rebuild the join as usual.
   Keep the `InputView` in `Dimension` until the last borrowed view
   drops. Preserve source order, NULLs, duplicate keys and selection maps.
3. **Miss.** Keep the ordinary query's output path authoritative. Offer
   each original unqualified page to a private, disposable candidate
   before filtering, including pages that the filter rejects entirely.
   Qualify, filter and consume the current input exactly once. Track the
   transport of **every** page. In
   [the heap reader](../crates/cassie-engine/src/executor/scan/typed.rs#L329),
   a lane decline followed by document decoding invalidates capture for
   the remainder of that scan. A previous page can leave `lane_slots`
   populated. The [mixed transport fixture](../crates/cassie-storage/src/adapter/streaming_scans/tests/typed_lanes.rs#L198)
   illustrates the sequence of lane, document and lane reads.
   Share the proof of uninterrupted lane reads with diagnostic capture.
4. **Finish.** Require a nonempty, ordered, schema-consistent input with
   confirmed native EOF. A short page alone proves nothing. At 256, 512,
   768 or 1,024 rows let the ordinary loop read through its terminal
   empty page. On row 1,025 drop the candidate and continue the same
   scan. Empty inputs bypass admission.
5. **Publish.** Once normal dimension assembly succeeds, compact only
   the unfiltered pages into one independently owned `TypedBatch` in
   source order. A single complete page can reuse its physical backing.
   Use typed constructors with checked sizes and pre-admitted buffers.
   Validate schema, domain, validity and `finished_bytes`. Check
   interruption again, then atomically publish under the proven key.
   Cache only the input columns. The ordinary query keeps its own
   result on a miss. Release the producer's extra compact view after
   publication. When the cold result borrows the original single page,
   retain its lease through the join as today.

Give entries an explicit origin and layout. Existing single-page dimensions
remain eligible for their established readers. A full 256-row page certified
by a subsequent EOF read uses the new rules. Compact dimensions require
the eligibility flag. Isolate the diagnostic page list from production
lookups, including the one-page case. Preserve its opt-in second-scan
policy and bounded demand. Prevent simultaneous copies of the same
projection by bypassing a competing fill in diagnostic mode.

Under the directory lock, compare the same family, physical relation,
schema revision and ordered fields. Drop an identical concurrent fill.
Reject a late older table version. A schema change creates a separate key.
Apply this rule to every producer sharing that directory. A reader holding
an older snapshot continues with its own valid view or scans its snapshot.
Compare versions only within the same live family and physical relation.

### Memory and failure handling

- Use the existing 16-entry directory. The residency limit is the minimum
  of the lane limit, 32 MiB and one eighth of shared query memory. Disable
  reuse when the shared pool or cap is absent. Pre-admit a bounded page
  directory, descriptors, spare capacity, retained columns, dictionaries,
  null maps, strings, conversion scratch and simultaneous source and
  destination capacity. Count physical backing once, with separate local
  exposure for each reader. Preserve the [ownership contract](typed-batch-contract.md#ownership-admission-and-terminal-cleanup).
- Reserve space for up to four source handles. Reuse their existing
  physical leases, charging the additional directory and spare capacity.
  During compaction hold both source and destination charges. Admit the
  destination against the cap once, then move its reservation into the
  entry. Release provisional charges after dropping the source handles.
  The current `insert` acquires a fresh reservation. Split admission from
  publication so a pre-admitted owner cannot be charged again.
- On a miss, use a bounded provisional slot with a unique fill token.
  Readers can only see published entries. Park the candidate in its slot
  before mandatory allocations. Extend the shared cache's nonblocking
  reclamation to discard provisional owners. The [local callback](../crates/cassie-runtime/src/statement.rs#L298)
  is installed once and already serves prepared expressions. Compose
  both owners under that callback, with weak references shared across
  captured reads. Reclaim unpinned entries still charged to the producer.
  If registration cannot be proven, skip capture. Keep the reclaim path
  allocation-free. Hold no directory lock across allocation, scans, filters
  or compaction. An invalidated fill token can never publish. A local
  owner must be detachable without waiting on the global directory.
  Test lock contention while a mandatory reservation needs those bytes.
- This matters when a predicate rejects an entire page. The ordinary
  query releases its backing, while an unfiltered candidate can keep it
  alive. If the next mandatory reservation needs those bytes, release
  the optional owner and retry only that reservation. If a compact
  candidate cannot be made reclaimable, bypass it. Keep any new callback
  and slot overhead within the measured cost of the experiment.
- Add an optional reservation mode for the fill, including compaction
  scratch and descriptors. Refuse it without invoking the global cache
  reclaimer, evicting unrelated hot entries or recording a mandatory
  failure. Reserve before cloning strings and nested values. The existing
  `star::concat` clones cells before growing the variable-size reservation.
  Use a pre-sized typed builder for the new compact copy.
- **Hit headroom.** Exposure alone is insufficient. A cold selective scan
  can discard three pages and keep one. A hit may pin all four until the
  join ends. Before committing to a compact hit, require a conservative
  bound for exposure, predicate scratch and remaining live work through
  the final probe, including hash builds and output maps. Use checked
  bounds from operator demand and proven cardinalities. For example,
  bound both hash builds by their dimension lengths and live probe maps
  by the execution batch limit. Include the aggregate state and variable
  payloads. Bypass when any term is unknown or the total exceeds available
  headroom. A planner estimate cannot authorize a hit. Test a wide TEXT
  column with one final match at budgets just above and below the cold
  peak. Include a case where exposure alone fits but a later allocation
  would fail.
- Drop an optional fill in full on refusal. Propagate real storage,
  evaluation, cancellation, deadline and mandatory memory errors.
  Never rewind a cursor or repeat a predicate after execution starts.
  Eviction removes discoverability. Pinned entries retain their charges
  until the last reader releases them.

### Qualification before rollout

First prove the eligibility and memory bounds on the five target queries.
If an unbounded downstream operation prevents reuse, record the reason
and measure the remaining eligible queries before broadening the work.

Start with the existing [bounded reads](../crates/cassie-e2e/tests/sql_queries/issues/bounded_reads.rs)
and [owner tests](../crates/cassie-engine/src/runtime/finished_inputs/tests.rs).
Write regressions before implementation. Verify the production Docker
build separately because the diagnostic capture helpers are feature-gated.

One observed control uses two facts with amounts 2 and 5 on the first
and last dimension keys. Select the final date, invert the predicate,
update the first fact to 3, move the final date into the selected period,
then repeat. Both the 255-row and 257-row tables returned 5, 2, 3, 8, 8.
Today the 255-row scan counts are 255, 0, 0, 255, 0. The 257-row case
reads 257 every time. Its acceptance sequence is **257, 0, 0, 257, 0**.

| Case | Required observation |
| --- | --- |
| 0, 255, 256, 257, 512, 1,024, 1,025 rows | Empty and oversized inputs bypass. Eligible nonempty inputs read N then 0 rows. A fact matching only the last row remains visible. |
| Predicate selects only the final page, then only the first | Correct answers from one unfiltered entry, including NULL and duplicate keys across the boundary. Check aliases, changed field order and projection misses. |
| Fact-only write, dimension commit, rollback, old reader, schema change and revoked grant | Correct snapshot and privileges. Fact writes retain eligibility. A committed dimension change reloads the full dimension once for the new version. |
| Late document fallback, refused final page, cancellation and deadline | Zero partial publication. Check mixed transport with a deterministic forced decline. Ordinary scan and error semantics hold. |
| Tight local and shared budgets, pinned eviction, competing fills, prepared expressions and restart | Match the cold reference at admission boundaries. Discard optional captures before mandatory failure. Retained bytes release at last owner. A new runtime starts cold. |

Record physical rows, heap transport, hits, misses, fallback reasons, retained
and peak bytes, evictions and compact builds. Count a hit only after exposure
admission. Keep the accounting, sales and control answers exact with result
caching off. Require zero warm dimension reads and zero warm concatenations
for eligible entries. Check cold, first and warm costs independently.

Compare equivalent builds using same-image controls, then six alternating
Docker pairs on the fixed 14 queries. Use five warmups and 100 checked
requests per query per arm, 2 vCPU and 4 GiB per container. For each
accounting report apply the [local evidence gate](evidence/tier3-application-2026-12-20/README.md#where-to-reduce-work)
of five faster pairs out of six, at least 5% lower median paired p50 and
a change greater than twice the median absolute deviation. Investigate
any repeatable p95, cold-path or control regression before enabling.
Check the canonical PostgreSQL comparison with `python -m tools.parity`.

With a concurrent projector, measure the additional first-read cost C
after a journal change and the warm saving S in the same units.
If S is positive, a version pays for itself once warm reads × S exceeds C.
Measure journal changes separately from unrelated writes. If reuse fails
that test for the intended traffic, keep the current execution path.
