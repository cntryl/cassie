# Performance Contracts

This document is the canonical owner for query-pattern access paths, bounded-resource behavior, read and write amplification, and benchmark evidence. It defines machine-independent contracts. Latency observations are comparative and always labelled with their environment.

## General Contract

Every performance-sensitive query family must prove:

1. exact result cardinality and semantics against a reference path;
2. the selected physical access path and any fallback reason;
3. bounded storage reads, candidate rows, result rows, memory, and workers;
4. cancellation and deadline checks inside long-running work;
5. no execution-result-cache hits unless the benchmark explicitly owns cache behavior;
6. one complete artifact from a single commit, toolchain, profile, and fixture definition.

Missing access-path evidence is a failed contract, not permission to infer the intended path from latency.

The selected #808 source consumer has a Tier 2 engine owner,
`tier2_subsystem_generated_sources`, for 2k logical generator cardinality and a
Tier 3 e2e owner, `tier3_system_generated_sources`, for 100k cardinality. Both
use the same filtered LIMIT 16 query under disabled result caching and Midge
memory mode. They compare source-domain growth without seeding expanded input
rows. The 100k scenario keeps its existing ID while moving to the Tier 3
representative contract; the duplicate 128-statement parser timing is retained
only by `cassie-sql` as `perf.sql.parser.128`.

## Query Memory and Results

The required end state uses one shared tracker for query-owned materialization: sorts, distinct sets, hash tables, aggregate state, recursive working sets, graph frontiers, search candidates, portal buffers, and execution-result-cache payloads. Operators must reserve before allocation and release on drop. Exceeding the configured query budget returns SQLSTATE `54000`.

The persisted-fulltext memory fixture distinguishes SQL admission from executor
loading. Its configured 1,024-byte `execute_sql` request must reject with `54000`
and retire its tracker; that request can reject before persisted reads begin.
A separate invocation of the same compiled plan through the public executor with
explicit 1,024-byte controls must observe persisted loading before its memory
rejection and release that actual tracker. The same plan under ordinary controls
must return five rows, increase persisted posting reads without row-scan fallback,
and release its result tracker. Fixture writes use ordinary setup controls only;
these probes neither raise the tested request limit nor claim that low-budget SQL
admission itself reaches scoring. This exact two-boundary regression passed at
`843500f8`; the [qualification record](evidence/runtime-closeout-2026-11-17/README.md) preserves the earlier
failed scan oracle, subsequent mechanical initializer change and source identities.

Execution-result caching keeps its separate entry and serialized-payload byte limits. Immutable result payloads, resident keys and backing directories retain narrow reservations through their actual last owner. A distinct requesting query admits its own result exposure before a cache hit. [#766](https://github.com/cntryl/cassie/issues/766) completed the selected cache and result-ownership qualification. [#849](https://github.com/cntryl/cassie/issues/849) owns the final evidence ledger for native resource and restart qualification. Serialized cache limits do not measure retained capacity or process RSS.

On 2026-10-11 the user selected the A+O
[Query Result Ownership](query-result-ownership.md) contract for the next #766
batch. The implemented APIs use immutable shared QueryResult, REST and EXPLAIN
payloads and owned transfers retain narrow memory reservations through final
owner drop, including encoded HTTP frame buffers. They retain no full query
controls, statement-read snapshots, cancellation, request or session scopes.

Physical payload/key/container allocations remain charged to their producing
query's tracker while retained. Each different requesting query separately
admits the exposed result footprint before a hit; its new conversion/encoding
buffers charge its active admitted tracker, never an unrelated cache producer.
Same-query aliases share admission. Account actual backing capacity and old/new
overlap before allocation; clear does not release retained map/deque capacity.
Required construction, conversion, encoding or hit admission returns `54000`
before denied allocation or partial success output. Optional result-cache insertion
may skip before extra allocation with `memory_budget` bypass, preserving the
valid admitted query result. Failed admission records no successful hit.

Preserve the existing serialized-payload byte setting and `bytes` observation.
The `execution_result_cache.accounted_retained_bytes` observation reports SQL cache
retained capacity separately; physically shared allocations count once while
requester exposure is a distinct query charge. Release evidence follows live
owners. The selected contract keeps per-query accounting across public result
transfer and cache retention. The selected scale and skew workloads have separate
relational efficiency evidence. [#1751](https://github.com/cntryl/cassie/issues/1751)

`query.current_accounted_memory_bytes` observes the latest recorded query's
tracker through a weak reference. SQL execution registers the tracker at entry
and completion, making retained work observable while a query is running. It
can remain positive afterward while result or cache owners are live, and follows
their actual release. It is not a sum of concurrent or previously recorded
queries. The cumulative
`query.peak_accounted_memory_bytes` keeps the largest observed individual-query
peak, including later frontend buffer growth observed through that tracker.

`CASSIE_QUERY_MEMORY_BUDGET_BYTES` configures the per-query accounted-memory budget (default `268435456`, 256 MiB); the unreleased temporary-spill name is not accepted. `CASSIE_MAX_RESULT_ROWS` sets an optional result-row limit; without it, only the memory budget bounds a result. Operators stay within accounted memory or fail with `54000`. The [opt-in local pgwire sort path](pgwire-transaction-contract.md#local-paged-order-by-spill) also admits bounded ordered scratch for specific scans.

Eligible single-table RowStore projections with a positive `LIMIT`, unaliased
projections, and direct `BIGINT` or `BOOLEAN` order keys use the statement's
controlled cursor and exact predicate. A checked `LIMIT + OFFSET` bounds retained
candidates. The cursor still visits the full input to determine the winners,
including NULL placement and deterministic ties. The same query budget admits the
current row, keys, heap backing, and result handoff. A window too large for that
budget returns `54000`.
Unfiltered reads with one order key keep their existing access path.
The executor preserves the selected index and covering paths. [#1674](https://github.com/cntryl/cassie/issues/1674)

Execution-result caching is configured by `CASSIE_EXECUTION_RESULT_CACHE_ENABLED` (default `true`), `CASSIE_EXECUTION_RESULT_CACHE_MAX_ENTRIES` (default `64`), and `CASSIE_EXECUTION_RESULT_CACHE_MAX_BYTES` (default `67108864`). Eligibility is decided from the resolved physical plan. Explicit transactions, virtual catalogs, provider-backed work, random and clock-dependent builtins, `TABLESAMPLE` without `REPEATABLE`, functions that read the connection or its authority (`pg_backend_pid`, `current_setting`, `has_*_privilege`), session-mutating builtins (including qualified calls and calls through views), and non-immutable user functions bypass the cache. A pgwire statement outside `BEGIN` runs in an implicit transaction. It uses the cache unless an earlier statement in the same message or extended-query batch staged a change. A text parameter that names the current time, such as `now` or `today 12:00`, also bypasses it. Safe keys include normalized user, database, search path, the schema of the session's temporary tables once it has held one, session-settings fingerprint, parameters, execution mode, output profile (pgwire or embedded), schema epoch, and the version of the rows the statement reads. Access is checked before the lookup.

That version belongs to the tables a statement reads, followed through views, joins, subqueries and CTEs, so a write to any other table leaves the result in the cache. Two reads that find the same last change among those tables read the same rows. A statement whose result may depend on more than those rows uses the database's data epoch instead, and any write in the database outdates it. That applies to user functions, system functions, table functions other than `unnest` and `generate_series`, column-store tables, materialized outputs, tables with a rollup, tables with a full-text, vector or hybrid index, and views whose body has a CTE. A newer result replaces the older one for the same statement, so a busy table holds one entry for each statement.

Cached query plans outlive writes. Rows change which plan is cheapest, not whether a plan is right, so a plan records the row count and sample generation that its estimates used for each table in its `FROM` clause. Both the in-process and the stored plan cache reuse it until one of those tables gains or loses more than 50 rows plus a tenth of its planned row count, or its statistics are built again. Startup builds statistics again for a table written since they were last built, so its stored plans are made again from the new samples. Schema, role, feedback and settings changes invalidate plans as before.

The #1864 scalar star experiment keeps at most one executable descriptor per
shared physical plan. Its checked ownership bound is 64 KiB including retained
strings, expressions, schema fields and allocation metadata. Oversized or
unproved descriptors run ordinary preparation. The memo expires with the plan
and carries no query reservations, session references, rows, parameters,
errors or mutable aggregate state. Regular request admissions still apply.
Trace-only `typed_plan_work` observations identify phase, outcome, elapsed
nanoseconds, work count and retained descriptor bytes. Timed comparisons run
with tracing and result caching off.

For #1871, the planner follows live FROM subqueries, set branches and CTE
definitions when recording dependencies. It uses the existing scope and
reachability rules, excludes unused SELECT definitions and resolves physical
relations independently of aliases. The estimate algorithm and change
threshold stay the same. The compiled-plan cache key advances to 39 so older
stored plans with incomplete dependency lists are rebuilt. The persisted
plan representation stays the same.

When SQL execution-result caching is disabled, a cacheable statement still
prepares its normal plan-cache identity and checks the request controls.
It skips the separate execution-result key and its query-memory admission.
The existing result stage reports the disabled bypass at the same point.
A skipped admission has no result-key memory-budget bypass. Enabled result
cache keys retain their normal input identity, admission and lifetime.

Typed heap scans keep a decoded-lane cache, configured by `CASSIE_LANE_CACHE_MAX_BYTES` (default `67108864`, `0` disables). Unlike the result cache it caches no query output: every statement still plans, filters, joins and aggregates, but a complete typed-lane scan of a table that has not changed since a previous scan reads its decoded column lanes from memory instead of decoding heap rows. A table is admitted on its second unchanged scan. Each database family's publication owner records the publication epoch of every heap change per relation, a read-only snapshot records the latest publication that had finished when it opened, and an entry serves a snapshot only while the relation is unchanged after the older of the two epochs. A commit in flight therefore holds back only the tables it writes. Range deletes, native writable handles, database retirement, writer handoff and cloud storage retire or disable the cache conservatively.

A row table's columns of the types `BOOLEAN`, `SMALLINT`, `INTEGER`, `BIGINT`, `REAL`, `DOUBLE PRECISION`, `NUMERIC`, `TEXT`, `VARCHAR`, `CHAR`, `UUID`, `DATE`, `TIME`, `TIMESTAMP` and `TIMESTAMPTZ` have typed lanes. A complete row of the current schema is checked against one fixed row start. A row written before a column was added, renamed or dropped, or without some of the columns, is read by field id, and a column it does not have is NULL. A row whose header, directory or value does not pass the checks goes through the document decoder, which reads it or reports its error.

Point reads of heap rows, through primary-key and secondary-index lookups, keep a row cache configured by `CASSIE_ROW_CACHE_MAX_BYTES` (default `33554432`, `0` disables). It applies the same validity rule per row: an entry records the publication epoch of the snapshot that read it and serves another read-only snapshot only while the row's table is unchanged after the older of the two epochs. Snapshots with staged or uncommitted changes neither read nor fill it. Entries live in two generations bounded by the byte budget; a full current generation retires the previous one.

Scalar index probes keep an index probe cache under the same rule, with a quarter of the `CASSIE_ROW_CACHE_MAX_BYTES` budget. An entry holds the ordered index entries one read-only snapshot found for one exact probe (index, equality values, bounds, direction and limit), at most 64 entries and 8 KiB, and only when the scan visited every entry. A hit replays those entries through the same cancellation, deadline and per-entry memory checks as a native scan. A write of a scalar index entry counts as a change of its table, like a heap row write, and a range delete that may hold index entries counts as a change of every table in the database, so index builds, repairs and drops retire cached probes. Activity is reported under `storage.index_probe_cache` in `/metrics`.

The scalar index selectivity check can also keep a positive count proof in
the same budget. Its key has a separate namespace from ordered row probes
and identifies the exact index, encoded equality prefix, bounds, inclusivity,
direction and scan limit. A checked scan that reaches its threshold proves
that an equal or smaller threshold will also be reached on an unchanged
snapshot. A completed scan below the threshold that visits more than 64
entries proves their exact count for any threshold on that same probe.
Short complete probes keep their ordinary row replay. A larger threshold
than a lower bound, an interrupted scan or an unavailable proof requires
the ordinary visitor. A proof supplies no rows. Request controls are checked
before and after a hit. Staged, unproved and per-entry controlled scans bypass
this reuse. A hit avoids entry visits and is counted by the probe cache.

The #1875 finished heap input experiment is opt-in on a diagnostic instance.
Enabling it with a nonzero shared cap retires the instance's raw lane cache.
Only a complete integer projection with a proven snapshot and
shared budget can enter the existing finished-input cache. The second
matching scan may admit it. The first scan remembers only its version and
field set. A matching read keeps its owner through the scan and recomputes
the current filter and aggregate. An initially smaller demand bypasses reuse. Ordinary
dispatch keeps its current lane policy pending paired direct-path evidence.

The #1875 direct star join path can admit one through four original heap
lane pages, up to 1,024 rows, into this same cache on the first complete
dimension scan. The cursor must prove the family, relation, schema, field
order and visible version and reach EOF without a document fallback. Empty,
oversized, staged, mixed and unproved reads follow ordinary execution.
Admission is optional. Local or shared pressure can retire a provisional
capture before publication. Older or equal fills leave a newer or equal
owner in place. Pinned pages count against the cap until the last reader drops.

Each star join qualifies and filters the unfiltered pages in their original
order. A hit charges local exposure page by page, releasing rejected pages
and retaining borrowed columns through their use. Surviving pages combine
with one column of charged scratch for integer, DATE and TEXT projections,
preserving selection order and dictionary thresholds. Each statement builds
its own hash index. The separate diagnostic heap scan keeps its second-read
admission policy.

Before reusing a multi-page dimension, the request checks that the shared
pool has room for its entire remaining local budget while the pages are
pinned. If this conservative check fails, the original scan runs before
any cached page or predicate is used. Single-page reuse keeps its existing
policy. The check observes current claims. Subsequent allocations still
require ordinary admission and can fail under concurrent pressure.

Every commit published for a database family advances the family's publication epoch, so two read-only snapshots that report the same epoch hold the same committed family state. Catalog metadata decodes (row schemas, collection metadata, constraints and scalar index records) are shared among snapshots at exactly one epoch: each family keeps the decodes of its latest observed epoch, bounded to 4096 entries and 8 MiB of stored bytes, and a read at a newer epoch replaces them. A cached decode reserves the same query memory as a stored decode. Snapshots without a known epoch (writable, staged, native-writer, shared-writer, cloud, retired or dropped families) read storage as before.

ColumnStore table scans enumerate bounded marker pages and reconstruct only requested fields
under the same shared controls as RowStore. Field reservations grow from fetched compact bytes
before decoding or retaining output, and the marker and fields use one readonly storage
transaction. The controlled cursor remains selected when multiple scan workers are configured;
ordered row-only shortcuts continue to decline ColumnStore. Staged replacements and deletes
merge through the existing session cursor. These are bounds on accounted query-owned state;
planning, storage caches and total process RSS are separate observations.

The typed document reader can fill its requested RowStore batch directly
from the pinned cursor when the session has no staged changes and neither
cursor holds a pending row. Zero demand leaves the cursor untouched. A
full page does not probe the next key to establish exhaustion. Staged
changes, either pending row and column sources retain the ordinary session
merge.

Row cursors share storage scans between rows. Opening a Midge scan searches
every memtable and every overlapping file, so its cost grows with recent
writes to any table; a scan per row made every read slower after a write
burst. Each scan requests the caller's demand or the cursor's next page,
whichever is larger, and never more than 256 entries. Pages grow from 2
entries to 8, 32, 128 and 256, so a cursor that stops early has read little
it did not use, and an ordered cursor never reads past its row limit.
Entries beyond the demand wait undecoded in the cursor, so a damaged row is
reported only when it is reached. They hold at most 64 KiB of query memory
or a sixteenth of the budget, whichever is smaller, and none once the
request has used half its budget. Each entry gives its bytes back when it is
taken. `query_scans_opened_for_diagnostics` counts the scans.

The direct batch keeps per-entry interruption checks, scan hooks, historical
field projection and admission before decoding. Once the iterator owns
its bounds, the temporary query can release its separate resume-key copy.
The shared prefix stays charged through iteration. The cursor retains the
last key and admits its replacement before releasing that key. Each
document covers its page slot through conversion. Midge applies its
ordinary bounded scan cache policy. Report scan starts, visited keys and
completed typed batches separately for first and repeated reads.

A heap cursor computes the projection's expansion factor and field
overhead when its first row needs a provisional reservation. It reuses
those two values because its schema, projection and alias mode stay
fixed. Each row still checks its own key and payload sizes, reserves
memory before decoding and adjusts the charge to the decoded size.

After admission and a valid document ID, a typed heap page can resolve
one to eight requested `INT` fields once for that page. Direct decoding
requires a current schema of at most 64 contiguous fields with unique
names, no aliases and no retired fields. Each row must prove full presence,
no nulls, the current schema version and an ordered directory covering
the payload exactly. Only the selected values are interpreted. Each must
be a stored integer in the SQL `INT` range. If any check fails, the
ordinary projected decoder handles the original bytes with the same
historical alias policy, hooks and error behavior.

Full-shape RowStore scans use the controlled source cursor before conversion with any configured
worker count. Source reservations overlap converted row buffers, lookup state and type metadata;
parallel conversion uses the shared worker permits and joins every admitted worker on failure.
Generic collection sources keep that conversion reservation attached to their returned rows,
including qualification aliases and lookup state. Loaded joins admit the complete left input
before reading the right source, and admit each input before flattening it. Existing buffer
capacity and temporary old/new batch overlap remain charged during that transfer; an origin
reservation does not admit a derived row's additional allocations. Partial output batches retain
only their actual row slots.
Ordered row-ID pages use bounded reads from one readonly transaction, accounting continuation
keys, both source lookaheads and projection copies before decoding or constructing rows. Their
forward/reverse merge preserves authoritative row precedence over legacy document keys.

Scalar join kernels admit copied build keys, tables and combined rows before construction.
The output reservation continues through text-field discovery and exact-sized batch construction,
then remains attached to the returned rows. Join success and adaptive replacement success are
published after that handoff and the final control check. Bounded join probes use controlled
source and point readers, retaining source decode guards through projected and qualified copies.
Each heap point reader resolves its schema, snapshot, proof and size terms at
open. A complete typed row needs no document decoder. The first admitted row
that requires document decoding prepares one plan from that reader's schema
and projection, with historical aliases disabled. Both read methods reuse
that plan for the reader's lifetime. Missing rows and failed admissions skip
this preparation.
RowStore probe cursors merge authoritative rows and legacy documents by row identity; queries
without `ORDER BY` do not promise the earlier modern-first visitation order.

Filtered aliased integer join chains may use a nonunique leading prefix or a
composite range to collect candidate row IDs. They charge the directory to
the request, restore lexical row-ID order with interruption checks, and
recheck the predicates against authoritative rows. A search score or snippet
that needs the joined corpus uses the ordinary join before filtering.

An inner join step can reuse a completed integer equality probe within one
statement after verifying the schema, relation and exact index descriptor
against the pinned snapshot. The bound scalar index must be unique on that
one field, with no predicate or expression. Nullable keys are eligible for
non-NULL equality. NULL inputs skip the probe. The ordinary traversal
visits every candidate of a composite prefix or nonunique step for each input.

With probe directories enabled, a linear chain projecting and ordering
only plain columns of the final relation under `SELECT DISTINCT` can
expand each integer key once per step. Every step must read its key
from the immediately preceding relation. Each first visit checks all
matching rows and their own predicates. Only the final row supplies
output fields, and normal ordering still runs before projection.
Grouping, HAVING, windows, computed outputs and DISTINCT ON retain the
ordinary traversal. A literal equality on the final join key can reject
other keys before lookup and bind the second field of the preceding
two-field index when that field supplies the key. The final join still
checks the authoritative row. Each key set and both seek components
are charged to the request. A fresh refusal discards this attempt and
uses the same ordinary rerun described below.

The completed terminal-only traversal can discharge DISTINCT after ordinary
ordering and projection by checking a projected integer key. The terminal
index locator must verify a unique, single-field scalar join key. The
leading ORDER BY must name that exact qualified column, and the projection
must contain it as a direct column. The check uses its actual projection
position, including when it follows other output fields. Every projected
key must be a non-NULL integer in strictly ascending or descending order
across all batches. Other projected cells must have ordinary integer,
text or NULL values with compatible metadata. Keep the existing projection
admission through result delivery and check interruption throughout the
proof. Nonunique indexes, ordinary traversal retries, unsupported projection
shapes, unretained output, and declined proofs still use generic DISTINCT.

In this traversal a predicate-free intermediate step can pass the next
integer key directly from an authoritative point read. A whole-row proof
maps the exact catalog names to stored lanes. An explicit projection
can supply two unambiguous integer fields by exact name. A NULL key
never joins. When the final whole-row proof covers the selected integer
and text fields, the join admits the requested entries, qualified aliases,
lookup and text storage before moving those values into the result.
Every hit still checks its incoming key. Unproved hits use ordinary
conversion of that same read, including predicate evaluation.

For a prepared single-integer equality seek, the join can borrow the row
identifier from each entry through its callback. It uses the ordinary
probe key, snapshot check, cursor, ordered replay and covering-field
validation. The visitor holds the same admission through the callback.
The reader still resolves the ambient statement at every seek. Other
requests keep the ordinary visitor.

Compact terminal rows with the same proven field order share one set of
names and qualified aliases within an execution. Each output retains its
own values and admission, including the shared lookup backing. Text-field
discovery can skip a repeated exact spelling already in its field set.
Index seek diagnostics retain unchanged labels and count every seek.

Each eligible step owns its own directory, even for aliases of one table.
Only a complete cursor can establish a miss, an authoritative row that
fails a dimension-only predicate, or a qualified row whose key matches.
Stale or ambiguous hits never populate the directory. The directory,
keys, outcomes, growth overlap and retained rows stay charged to the
request. Each replay checks interruption, preserves driver order and
repeats downstream work, including admission of combined and output rows.
Index seek counters count storage probes. Replays can add output rows
without adding seeks.

After allocation of the probe directories begins, a fresh local or
shared memory refusal permits one deterministic rerun of the ordinary
join without probe reuse. The serial executor discards both directories,
projections, scratch and unpublished output, checks interruption and
verifies the original driver on the same pinned statement snapshot.
Rebuilding the original driver keeps an affordable selective range
available even when an off-range row would exceed the budget.

The ordinary join retains its own one-way fallback. If an optional
prefix or range encounters a separate fresh memory refusal, it drops
its unpublished work and uses a verified scan with ordinary probes.
A refusal before probe directory allocation starts goes directly to
this driver fallback when eligible. At most three physical traversals
can begin, one with reuse, one with the ordinary indexed driver and
one final scan. A unique equality driver keeps its index. An initially
unanchored driver stays a scan. Every transition checks interruption
and requires its own fresh request refusal. Cancellation, deadlines,
independent errors and final scan failures propagate. Only the
successful join publishes rows.

A typed star aggregate (`SUM`, `COUNT`, `MIN` and `MAX` over a fact relation
joined to its dimensions) reads only the fact rows the chain's index anchor
selects when that costs less than a typed scan. The selection must stay below
one sixteenth of the fact relation's row-count hint, and its point reads plus whole
dimension scans must cost less than the chain's per-row probes. Selected rows are
read by key in row-identity order, in the statement snapshot, through the same
typed lane decoder as the scan, and the full fact filter is applied again. A
staged session change, an undecodable row or a missing hint makes the fact
relation scan whole. `read_paths` records the index seek, prefix or range read in
place of the fact relation's scan rows. Committed SQL writes move the in-memory
row-count hint by their row delta. Field and index statistics keep their sampled
count, so a consumer that compares the two treats them as stale.

A read of one row-store table with a filter gets only the rows that its indexes
name when that costs less than reading the table. The reader decides how many
rows are worth naming: a third of the table, or 128, when it decodes whole rows,
and one in 64 when it reads typed columns, which it scans whole below 1,024 rows.
Every index that covers a condition is read a little before one is preferred, and
no index is read further than those bounds. An index is resolved once per
statement, however many values an `IN` list has. The ids are charged to the query
memory budget, the rows are read by key in the statement snapshot, and the full
filter is applied to them. The rows that a transaction has staged take the place
of the stored ones. Scores of a full-text search still use every row.

When collecting field demand, an indexed join chain can borrow both parts
of a bound `qualifier.field` reference if each part matches
`[a-z_][a-z_0-9]*`. Other spellings use the charged identifier parser.
Both paths check the stored field name and type and keep the same
full-row fallback. The chain consumes only row IDs from scalar index hits.
Each hit retains its full memory charge during the visit. The reader may
skip building a covering map only after validating every field name as
UTF-8, every value as a complete signed or unsigned integer, and the end
of the record. Other covering values use the ordinary decoder. The
statement snapshot, cursor controls and authoritative row checks still
apply to every probe.

Scalar sorting accounts owned semantic keys, copied type metadata, tie strings, run and heap
backing, and actual output batch slots. Key admission starts after scalar expression evaluation;
the typed expression pipeline has its own roadmap acceptance. Simultaneous build/replacement
owners retain their reservations until the replacement is complete.

Exact NUMERIC `power(...)` and `^` admit decimal-estimation scratch before sizing
the operation workspace, then reserve the bounded coefficient workspace before
exponentiation. Kernel checkpoints observe cancellation between integer-power,
logarithm and exponential steps. Scratch releases when expression evaluation
ends; returned numeric coefficient bytes remain attached to the expression
owner through the projected row's last clone. Temporal `to_char`, `to_date` and
`to_timestamp` admit template, input and output workspace before parsing or
rendering. Parsing scratch releases at function return; `to_char` output
capacity remains attached to the expression owner. Template scanning, input
digit scanning and rendering check cancellation at bounded intervals. These
bounds cover SQL scalar execution; they do not include process RSS or a single
native bigint operation's internal latency.

The native `cardinality` and `pg_catalog.cardinality` paths read SQL array element
counts without reserving NUMERIC decimal-rendering scratch. Their argument Value
directory and direct Param/Column native payload copies are admitted before
allocation on the active expression owner, which spans the argument lifetime.
Computed operands keep their existing evaluation controls and ownership; other
functions and schema-qualified UDFs keep their required generic workspace. NULL,
empty and multidimensional counts, cancellation and the default query budget
are unchanged (#1337).

`->`, `->>`, `#>` and `#>>` follow their selectors in the parsed document when a
chain of them starts at a stored JSON or JSONB column or at a parameter. Only the
selected part is written as text, so another extraction from the same row costs its
own result and no copy of the document (#2056). With constant selectors the memory
admitted before the expression runs is that of the selected part as well. Chains that
start at a computed value, such as a cast or `||`, and columns that hold a document as
text still read that text once for each extraction, and so do the `json_extract_path`
functions. The `json_extract_1_field` and `json_extract_10_fields` shapes of
`tier2_subsystem_operator_shapes` measure the cost of each further field.

Cancellation and deadline checkpoints bracket storage/decode calls and row conversion, and
check aggregate merge and adaptive replacement before success diagnostics. Checkpoints do not
interrupt an individual Midge, decoder or native sorting call, so this contract specifies
publication and cleanup boundaries rather than a universal cancellation latency.

For #1851, structured EXPLAIN ANALYZE reports grouped_star only for a
completed typed star grouping. Counts sum successful folds in the current
statement. joined_rows counts the accepted joined lanes delivered to grouping.
groups counts keyed groups before HAVING, excluding a separate ROLLUP total.
group_payload_bytes sums the final group ledger charges, excluding directory
capacity, batch scratch and output. It is not the statement peak. An ordinary
row fallback has no grouped_star record.

Statement preparation (#2054) is lazy. Successful native pattern programs
are reusable by effective pattern, match options and mode. Search buffers
and captures belong to each evaluation. Named bundled time zones are reusable
by name within the installed temporal session. Abbreviations, POSIX rules and
constraint programs keep their existing resolution paths. Errors and NULL
arguments do not populate the cache. Entries share a 64-entry ceiling and a
byte budget of min(1 MiB, query budget / 8), with query admission before
retention. Optional refusal leaves the ordinary evaluation available.

The stored JSON byte cursor checks interruption before the first byte, after each
1,024 consumed bytes and at end of input. An independently restored cursor
checks at its restored position. Consecutive actions on one active parser
source share its remaining byte interval and check cancellation at each step.
Returning from a nested source or an unsuccessful step starts a fresh interval.
A contiguous scan of a nonempty span of N bytes through EOF therefore checks
ceil(N / 1024) + 1 times. In the ordinary stored-value parser, internal work
checks cancellation at each interruption point and reads the deadline once
per 128 such points. This interval covers token work, directory updates,
object comparisons and materialization. UTF-8 blocks, byte cursor checks,
independent observer paths and the return boundary keep their own checks.
The work interval belongs to one synchronous parse. It ends on success, error
or unwind. Report byte and structural counts separately because repeated keys
and tree maintenance may do more work for the same number of bytes (#2421).

Streaming scan, filter, projection, limit, scoring, and eligible aggregation paths must keep memory proportional to batch size or the requested result window. Blocking operators may materialize only accounted state. Result-row limits are enforced while producing rows. Embedded APIs may materialize the final bounded result; pgwire portals retain resumable execution state. A portal's result-row limit is cumulative across resumes, and retained portal memory is charged cumulatively across all live portals on the connection. A resume or bind that would exceed either limit fails with `54000` without publishing a partial page; close, rollback, and disconnect release the retained state.

SQL parsing rejects text over 1 MiB, more than 100,000 lexical tokens, nesting deeper than 128, nested block comments deeper than 128, and pgwire simple-query batches over 256 statements. These failures are HTTP `400` or SQLSTATE `54000`. REST request bodies are collected through an 8 MiB limiter. Once a body crosses the bound, Cassie discards subsequent frames through end-of-stream before returning HTTP `413`; excess bytes are never retained, and a well-formed HTTP/1 connection remains reusable. Body idle and complete-request deadlines continue to bound that drain. Pgwire emits row descriptions, rows, and command completion incrementally through an 8 KiB per-connection send buffer, as PostgreSQL does: the buffer leaves in one write at `ReadyForQuery`, a frontend `Flush`, a COPY or authentication request, an error, when it fills, and before the server waits for the next frontend message unless pipelined input is already readable. Pgwire caps each backend frame at 16 MiB, and retains the generic 16 MiB frontend-frame cap for non-SQL bind and COPY data. Admin UI files retain their 8 MiB cap and stream in chunks no larger than 64 KiB.

The parser admits up to 128 operands along a logical expression path. OR and
AND share this limit across parentheses. A deeper expression returns SQLSTATE
`54000` before the parser constructs its tree. Boolean precedence and
short-circuit evaluation keep their existing semantics.

## Relational Access Paths

| Query pattern | Required path evidence | Bound |
| --- | --- | --- |
| Primary-key equality | Point lookup | Constant key reads plus row decode |
| Scalar equality or range | Ordered index prefix/range scan and candidate row fetch | Reads proportional to matching candidates and requested window |
| Scalar equality prefix with an ORDER BY the index does not provide | Index candidates, then a sort or heap top-k | Reads proportional to matching candidates; an index that also provides the order is preferred for a page |
| Covered lookup | Covering index decode without base-row fetch | Index entries visited |
| Ordered page | Order-compatible index scan | Page size plus bounded predicate skips |
| Keyset page | Exclusive continuation bound | Page size plus bounded predicate skips |
| `LIMIT` or `EXISTS` | Pull termination | No reads after the requested result is proven |
| Count or aggregate | Streaming or equivalence-proven aggregate/column path | Batch memory or documented aggregate state |
| Join | Named algorithm, legal order, estimates, build/probe bounds | Accounted build state and bounded workers |

Optimized reads preserve a zero result limit. Row-only ordered, full-text, and time-series
shortcuts decline column-store sources and use the supported column execution path. Scalar
probes decline constant expressions they cannot materialize, rounded integer-to-float bounds,
and timestamp-shaped character comparisons whose SQL instant semantics differ from byte keys.
Timestamp-shaped expression-index probes also use SQL filtering. Character expression
ordering declines byte-order shortcuts when its output may have that timestamp shape;
`lower(...)` output cannot have the required uppercase T/Z markers and retains its bounded path. Full-text scalar prefilters
require an unpredicated index and the same exact probe comparison. These fallbacks preserve
query results without changing stored index formats. The current
[mixed numeric SQL comparison contract](mixed-numeric-comparison-contract.md)
does not make a rounded FLOAT-domain comparison into one exact BIGINT-key
lookup: adjacent integer keys may both match. Keep the guard or prove a complete
candidate path with an authoritative residual before claiming optimization.
Query qualification does not complete unique/FK/concurrent constraint semantics
under #769 CON-05.

`EXPLAIN` must identify scans, ordering, filters, estimates, join order and algorithm, legality barriers, fallback reasons, and memory bounds relevant to the selected tree.

Inner-join planning selects the exact minimum-cost relation order through eight relations and uses deterministic greedy expansion above eight. For five through eight relations without an eligible join equality, the planner orders positive row counts directly. It preserves lexical and input-order ties, including when all costs saturate. The other exact cases continue to enumerate candidate orders. The `exhaustive` EXPLAIN label continues to describe exact order selection. Outer, full, cross, lateral, and correlated dependencies remain explicit legality barriers unless a semantics-preserving proof applies. Missing statistics use a stable conservative fallback, so identical schema and statistics snapshots produce identical plans and reusable plan-cache entries.

### Reads that the surrounding query narrows

- **Views, derived tables and `WITH` queries (#2034).** A condition of the outer
  `WHERE` that only compares output columns with constants is also applied inside
  the body, where it can name rows through an index. The outer query still applies
  it. The body is left alone when it has `LIMIT`, `OFFSET`, `DISTINCT ON`, `GROUP
  BY`, `HAVING`, an aggregate, a window function, a set operation or a volatile
  function. A `WITH` query is narrowed when it is the last one, is not
  `MATERIALIZED`, and the source of the query is its only reader. A `LIMIT` of a
  query without a filter or an order ends the reading of a body that has none.
- **Joins on expressions (#2039).** In a join without an equality of two columns,
  each side of an equality of expressions, such as `lower(a.x) = lower(b.x)`, is
  computed once per row, and the whole condition is evaluated for the pairs that it
  leaves. `last_strategy` is `hash`. The join compares every pair when an expression
  is volatile, has a subquery or fails for a row, or when the values are not of one
  comparable kind.
- **`LATERAL` (#2006).** A lateral subquery reads its source once for all outer
  rows, or by key when an index leads with the compared column, as a correlated
  subquery in an expression does. It runs for each outer row when it is volatile, has
  a subquery of its own, returns an outer column of type `json`, `jsonb`, `char(n)` or
  an array, or gives a table that the outer query also reads an alias (`FROM l, LATERAL
  (SELECT ... FROM l k ...)`).
- **Joined writes (#2033).** `UPDATE ... FROM`, `DELETE ... USING`, `MERGE` and
  writes with a subquery run their source first. When the condition compares a target
  column with constants or with a source column of the same type, indexes name the
  target rows, and no others are read. The statement scans the target when no index
  covers such a condition, when the source has more than 4,096 different keys, and for
  `WHEN NOT MATCHED BY SOURCE`, which can reach any row.
- **Small tables.** Reading a few columns of a table with fewer than 1,024 rows is
  faster than an index. An equality for each column of a unique index still uses the
  index when the table has more than 64 rows.

### Ordered pages from scalar indexes

For a query ordered by `created_at DESC, id DESC`, the predicate
`created_at < t OR (created_at = t AND id < n)` implies `created_at <= t`.
When the index has both keys after its equality prefix, Cassie reads the
matching part of the tie first (`created_at = t AND id < n`), then continues
at `created_at < t` only if needed. Ascending pages use the opposite bounds.
The same rule applies to supported two-field row comparisons with strict
inequality. Both reads use the statement snapshot and the original SQL
filter. A partial index still needs its predicate proved by the query.

This shortcut requires matching directions and exact integer or timestamp
keys with an integer second key. The date key layout orders BC dates and
expanded years by time. If the bounds, key order or null coverage cannot be
proved, the ordinary candidate or table read applies. Sparse filters can
also cause an ordered walk to stop and use that fallback.

`EXPLAIN ANALYZE` reports the actual read path, fallback reason and number
of index entries visited for the ordered page, including abandoned probes.

### EXPLAIN ANALYZE counter scope

Plain `EXPLAIN` describes the plan without executing it. In analyzed plans,
`operator_actuals` retains its existing fields. For ordinary operators,
`operator_actual_counts_scope=plan_estimate_and_statement` labels the input
as a plan estimate and the output and work as repeated statement totals.
The ordered join uses its legacy mapping of observed join work into those
fields and reports `operator_actual_counts_scope=ordered_join_legacy_mapping`.
Elapsed time remains statement-wide in both cases, as indicated by
`operator_elapsed_scope=statement`.

The optional `observed_operator_work` reports measured work for the ordered
join as a whole. It counts order-index entries, order rows, dimension probes
and base fetches, intermediate rows, rows joined before residual filtering,
and rows accepted afterward. Its absence means no operator measurement was
reported. The separate source-read and typed-aggregate observations describe
statement work, including typed attempts, declines and completions.

`runtime_diagnostics_scope=runtime_window` identifies the plan cache, parallel,
adaptive, switch, graph and column-vector runtime observations, which can
include activity from concurrent statements. The storage read and write,
temporary write, candidate and result totals in `diagnostics` belong to the
statement. Use the scope and the optional operator measurement when attributing
work. Keep diagnostic collection outside acceptance timing.

The #1869 source counter comparison runs with a manual **Bench Tiers 1–3**
dispatch using `tier=tier3` and `profile=full`. The typed primitive owner first
finishes its registered timings, then runs the embedded Sales quarter-fact scan
on one Linux ARM64 runner. Each of 100 alternating pairs checks the exact
result with a fresh 256 MiB request and result caching disabled. Both arms use
the same SQL entry point and ordinary runtime metrics. Only the enabled arm
initializes and updates the request-local source-read counters. The timings
include that initialization and SQL execution. Result checks, private work
readback and plain EXPLAIN are outside the measured interval.

`tier3-sales-source-counter-pair.json` contains the fixture hash, source and
runner identity, raw timings, signed paired differences, and p05, p50 and p95
for each distribution. The separate untimed checks report adapter-wide scan
opens and entries alongside request-local source reads, typed transport and
aggregate completion. The plain EXPLAIN in the receipt describes the plan.

`statement_peak_accounted_memory_bytes` reports the analyzed statement's
request memory high-water mark in bytes at execution completion. The value
includes earlier allocations charged to the same request, including its base
plan, and excludes subsequent analyzed-report formatting and result delivery.
It is a statement-wide measure of accounted memory. Plain `EXPLAIN` omits it.

### Ordered partial-index reads with unique dimension joins

A covering scalar btree can supply a tenant equality prefix and a requested
ordering when a matching WHERE conjunct proves partial-index membership.
For an inner join from this ordered source to single-column unique integer
keys, Cassie can read one index entry at a time and seek each dimension.
A missing dimension or a rejected joined predicate causes the cursor to
continue. LIMIT counts rows after these checks. Queries without a covering
source, matching order, visible indexes, or compatible integer join keys
use the ordinary join planner.

Stored timestamps include extended years and BC text whose byte ordering can
differ from SQL ordering. For a timestamp sort key, the executor reads at
most twice the requested window plus one sentinel from the tenant prefix. A
complete prefix containing only fixed-width UTC timestamp keys supplies both
the order proof and the retained rows for the dimension probes. Reaching the
sentinel or finding another encoding falls back to SQL ordering. EXPLAIN
ANALYZE reports the proof size and outcome, including unsuccessful attempts.

For this path, pgwire EXPLAIN names `ordered_index_nested_loop`.
EXPLAIN ANALYZE reports the source index entries visited, skipped entries,
qualifying source rows, source base fetches, dimension probes and base
fetches, intermediate rows summed across join stages, and final joined
rows. These counters belong to the instrumented statement. They measure
logical row and index operations.

### Bounded join selectivity and whole-ON placement

The finite [NDV-based ordering model](https://github.com/cntryl/cassie/issues/1341)
uses eligible field statistics to estimate intermediate rows. Its
[whole-ON placement rule](https://github.com/cntryl/cassie/issues/1342) preserves
the context required by correlated predicates. These estimates do not promise
general cardinality accuracy or a speed improvement for every query.

The existing unaliased base-table, all-inner join boundary stays unchanged.
Exact component-aware relation statistics take precedence over suffix matches;
otherwise a match must be unique. Missing or ambiguous base statistics use one
row, while a uniquely resolved entry retains its existing `row_count.max(1)`
fallback even when its field statistics cannot support selectivity. Quoted
relation and field spellings retain their supported identity.

An NDV (distinct-value count) estimate requires a hydrated collection and a
measured, non-stale field with `0 < distinct_count <= non_null_count` and no NULL
or missing cells. Writes change the row count and not the field statistics, which
stay usable until the two counts differ by more than a factor of two. When neither
column of an equality has an estimate, the planner takes one for the key of the
smaller table, so an ordinary write does not put a product of unconnected tables
before a connected one. Unsupported or ambiguous fields and expressions
decline that estimate. Only bare qualified-column equalities under `AND` are
eligible; `OR`, casts, functions, and `WHERE` selectivity do not supply join
reductions. Each equality retains the complete dependencies of its original
`ON` expression. It becomes usable only when the pre-resolved dependencies of
that whole expression are ready; conjunctions are not split to invent earlier
filtering. An unknown or correlated whole-ON dependency set declines that
parent's NDV estimate and keeps its complete predicate at the final join.
Other known parents retain their eligibility and readiness. Rebuilding uses
those same pre-resolved identities without partial raw-dot dependency guesses.
This repair preserves the existing alias, executor and SQL eligibility bounds.

Each extension starts with the prior estimated rows times the next base count.
At most one ready equality supplies the largest eligible NDV divisor, using
the prior NDV capped by the current prefix estimate and the next relation's
NDV. Duplicate, correlated and cyclic equalities are not multiplied. The cost
sums estimated intermediate rows; a cheaper Cartesian prefix remains legal.
Both bounded exhaustive enumeration and greedy expansion use this heuristic,
with deterministic lexical ties. Exhaustive enumeration reuses the checked
score of each shared prefix as it extends candidate orders, and leaves a prefix
that already costs more than the best complete order. Greedy expansion
scores each candidate prefix independently. No predicate, row limit, admission
decision, or publication guarantee is decided by an estimate.

Products and sums use checked `u128` arithmetic. Ceiling division uses quotient
and remainder, avoiding an overflowing `raw + divisor - 1`. An overflow returns
the legacy saturating cost for the entire candidate order. The private compiled
plan namespace invalidates earlier join-order plans in both L1 and L2;
authoritative data and formats do not change. Cache regressions require a fresh
NDV-order plan and a schema-valid legacy-order plan to return the same rows.
After seeding and independently reading back the actual prior-epoch artifact,
the normal query path must select the fresh order. Focused witnesses live in
`join_selectivity`, the private cost observations, the join-cost cache tests and
the memo lexical-tie test.
Historical failures and exact-source qualification evidence belong to the
owning issues and assembly/PR records.

## Retrieval Access Paths

Single-table `UPDATE` and `DELETE` fetch only the rows that an index names, charging just those rows to the query memory budget, and apply the complete filter to every fetched row. An index is usable as soon as it covers one top-level `AND` condition of the `WHERE` clause:

- `_id = value` is a point read.
- A comparison (`=`, `<`, `<=`, `>`, `>=`, `BETWEEN`) uses an index when it covers the index's leading keys. Later keys count while every key before them is compared by equality. Expression indexes and partial indexes whose predicate the filter implies qualify too.
- An `IN` list or an `OR` uses an index when every alternative does.

When several indexes qualify, each is read a little further in turn until one is finished, so the smallest answer decides the cost. The others are intersected with it while that takes less work than fetching the rows. The statement scans the table when no condition qualifies, when the indexes name more than a third of the table's rows (128 rows are always allowed), when the statement is joined, when the target is column-store, or when an index names a row that no longer exists. A bound has to be a constant of the column's own type; a comparison with a cast or a computed value does not use an index. `read_paths.dml_keyed_row_lookups_total` and `read_paths.dml_full_scan_total` count each outcome.

### Rows read by id

A `SELECT` that reads the rows of a scalar index range, and an indexed single-table `UPDATE` or `DELETE`, read the rows of their entries in batches of up to 128, from one snapshot and in entry order. Storage calls read one row each until a row was found, to learn its size. Each later call reads up to eight times as many rows as the one before. Reading ahead is optional, because the statement needs the budget more: a call reads no more than 4 MiB and one sixteenth of the query memory budget, at the largest row seen so far, and only one row once half of the budget is in use. The same limits hold for the shared query memory budget, when there is one. The expected size is charged before the read, corrected to the stored size after it, and released row by row. Rows larger than any row before them can therefore exceed the charge until the read returns. If they exceed the limits too, all but the first are dropped. Rows already read ahead are also dropped, and read again in smaller batches or one at a time, when more than half of either budget comes to be in use. Reading ahead evicts nothing. Cancellation and the deadline are checked between rows, not inside a storage call.

Rows that the transaction changed come from its staged changes. Rows of a column table, and rows read while a retained snapshot hides truncated rows, still take one storage read each. So do the rows of vector searches, ordered first-row reads and referential actions, the rows a joined write reads one by one, and the second read of each row that an `UPDATE` or `DELETE` changes.

### Rows that a write replaces

A write batch looks up the stored row of each write before it changes that row. When the table has a unique value and the batch has several writes, it looks them up twice. A lookup reads the current and the old-format key. After the first stored row was found, lookups read several rows per storage call, with the limits of rows read by id above. The limits that depend on query memory apply to writes that a query makes. A call never covers two writes to the same row, so the second write sees what the first one left. Column tables, and rows until the first stored one is found, are looked up one at a time.

### Index reads inside a transaction

A transaction that has changed a table still reads it through its scalar indexes. The scan merges the stored entries with the entries that the staged rows would have, in key order, and leaves out the stored entries of rows that the transaction changed or deleted. This serves `SELECT`, `UPDATE` and `DELETE` alike, so the cost of a read by key does not grow with the table. The merged entries are charged to query memory. Column-store tables, joins and aggregates over a changed table still read the table's rows.

For plain READ COMMITTED DELETE that only reads its target rows, admission and the fresh write-gated recheck retain staged changes from the target collection. The admitted IDs and row claims survive the wait, and the admission snapshot drops before recheck. Joined DELETE, data-reading expressions, and modifying CTEs keep their existing statement-start read ownership.

Full-text indexed execution reads persisted posting blocks and document statistics, computes exact BM25 scores, maintains a bounded result window, renders snippets from fetched candidates, and fetches only candidate rows. Eligible scalar equality indexes are intersected before row fetch. Transaction overlays and missing, stale, corrupt, or incomplete artifacts use an explicitly labelled row fallback under the same cancellation and memory controls.

For the two-column identity-and-score top-k path, an exact matching
`search` predicate whose terms syntax analyzes to one distinct term can
stream the persisted index without keeping candidate IDs or document
statistics for every match. Within the captured read, it validates ordered
posting blocks and their recorded counts, then validates source membership,
then decodes one charged statistics record at a time for private ranking.
If scoring fails, remaining artifact validation finishes before publishing that error. The same corpus-wide
BM25 scorer and bounded `OFFSET + LIMIT` ranking heap retain the existing
score and identity tie ordering. Result rows remain private until all
artifacts, the generation fence and interruption checks succeed. The
posting-read counter includes the separate bounded passes. Other query
shapes retain their established retrieval paths.

Ranked filtered full-text reads (`WHERE search(f, q) [AND <predicate>...] ORDER BY <score> DESC [, _id ASC] LIMIT n [OFFSET m]`, projecting `_id`, other columns, `snippet`, and `search_score`) use the same persisted postings and corpus-wide statistics. The search conjunct may appear anywhere in the `AND` chain. Every scalar equality conjunct with an eligible index is intersected with the posting candidates before any row is fetched, then candidates are visited in rank order. Rows are fetched only when a residual predicate or a non-identity projection needs them, and fetching stops once `OFFSET + LIMIT` rows qualify; the residual is always re-checked on fetched rows. Ties order by score descending then `_id` ascending, whether or not `_id ASC` is written. Transaction overlays, a missing index, damaged or stale artifacts, and a missing candidate row hand the query to the labelled exact row fallback, which returns the identical page. The result carries only the tenant's eligible rows while scores keep whole-collection BM25 statistics, so another tenant's term changes move scores without changing eligibility. The `search` metrics record each scalar intersection as `prefilter_input_candidate_count_total` (posting candidates), `scalar_candidate_count_total` (ids supplied by the scalar equality indexes) and `prefilter_filtered_candidate_count_total` (candidates that stayed eligible and matched). When this path hands a query to the exact row scan it adds a `ranked_filtered:<reason>` entry (`transaction_overlay`, `missing_index`, `invalid_persisted_artifact`, `missing_candidate_row`) to `retrieval_fallback_reasons`; the row scan itself counts the fallback.

Full-text index maintenance is localized. A committed document insert, update or delete reads the document's previous statistics record, analyzes the new text, and rewrites only: that document's statistics record, the posting block that owns the document for each term it gained, lost or changed frequency in, the count record of each term whose posting or block count moved, and one constant-size metadata record holding the exact corpus totals (documents, documents with text, total token length, term count). Bytes written and pieces rewritten therefore depend on the changed document and the blocks of the terms it touches, not on unrelated documents or unrelated vocabulary. The layout has no whole-vocabulary manifest: each term has its own record (`FTT1`), posting blocks (`FTB1`) are keyed by the document id of their first posting so one reverse seek finds the owning block, and a block splits into balanced blocks above 64 KiB and absorbs its right neighbor when it shrinks below 4 KiB and the pair fits in 32 KiB. Multi-document commits group their changes per term and block. Readers validate each queried term's blocks against its term record (block count, posting count, key placement, strictly increasing ids) and use the labelled row fallback on any mismatch. A stale generation, a different analyzer, or stored postings that contradict the changed documents are repaired by a full rebuild. The commit rebuilds the index in place only when the rebuilt index records total at most 1 MiB; a larger index is unpublished and recorded as maintenance debt in the commit, so the write still succeeds, and is rebuilt immediately after the commit while the collection write gate is still held. Full rebuilds (CREATE INDEX, `ALTER INDEX` analyzer changes, reconcile on open, maintenance-debt recovery and forced rebuilds) are staged in bounded storage transactions: the metadata record is deleted first, so readers use the labelled exact fallback with the catalog's current analyzer; old artifacts are deleted and new records written in batches of at most 5,000 records and 1 MiB of key and value bytes; one final transaction republishes the metadata together with any new analyzer options. A crash before that transaction leaves the index without metadata, which startup reconciliation rebuilds. Index write cost is reported separately from source-row bytes in the `search` metrics: `fulltext_maintenance_{operations,documents,index_pieces_written,index_bytes_written,index_pieces_deleted,terms_touched,posting_blocks_written}_total`, the per-operation `fulltext_maintenance_last_*` gauges, and `fulltext_rebuild*` counters for full rebuilds. Qualifying evidence is the equivalence suites in `tests/search/index_lifecycle/` (incremental state equals a clean rebuild), the write-amplification suite (counters do not grow when unrelated postings grow 10x) and the publication-interruption suite; the paired bulk-build and live-ingest profile at 10k and 100k rows is defined in `benches/tier5_scaling_retrieval.rs`; its measured operating point follows.

Measured paired profile (2026-11-20, one sample per row, Apple M5 workstation, `CASSIE_BENCH_DEPLOYMENT_PROFILE_ID=workstation-apple-m5-arm64-apfs`, local-disk storage with synchronous commits, 12-word documents over a 2,000-word vocabulary, writes through the Midge storage layer in 250-document batches, index-served ranked query `ORDER BY score DESC LIMIT 10`):

| Profile | Rows | Write rows/s | Index build ms | Query p95 ms | Index bytes per update | Rebuild ms | Fallback window ms |
|---|---|---|---|---|---|---|---|
| bulk build | 10k | 4,699 | 223 | 14.0 | 11,159 | 169 | 197 |
| live ingest | 10k | 4,265 | 0 | 13.1 | 11,159 | 167 | 204 |
| bulk build | 100k | 5,272 | 1,053 | 15.0 | 86,722 | 1,199 | 1,215 |
| live ingest | 100k | 2,108 | 0 | 22.6 | 86,722 | 1,980 | 2,446 |

The supported operating point is a disk-backed table of up to 100k documents with the index online during ingest: live ingest costs about 10% of write throughput at 10k and 60% at 100k relative to building the index after loading, query p95 stays within 23 ms, and a full rebuild or interrupted-publication recovery completes within 2.5 s. Bytes per single-document update grow with the posting blocks of the terms the document touches (each block is at most 64 KiB), not with the number of documents. Peak process memory was 1.7 GB for the whole run and is not attributed per profile. In-memory storage at 100k stalls the storage engine's memory budget (`midge write stalled: Memory budget exceeded`) and is not a supported operating point.

Hybrid indexed execution takes its candidates from the persisted postings, scores them with corpus-wide persisted BM25 statistics and the exact distance of each fetched row, and reads no ANN window ([hybrid composition](vector-filtered-search-contract.md#hybrid-composition)). It reads at most `CASSIE_ADAPTIVE_CANDIDATE_MAX` rows, one at a time, and keeps only the best ids, so the query memory budget is charged for the postings of the matches and not for their rows; more text matches than that, or postings that do not fit in the budget, take the exact row fallback. Every text match is read, so a hybrid statement with a selective vector part gets slower as the number of text matches grows. The fallback scores with the same corpus-wide statistics, reads the rows one at a time and also keeps only the best ids, so its memory grows with `OFFSET + LIMIT`; it retains the same cancellation controls.

Exact vector search reads lazy Midge cursor batches and retains only a memory-accounted top-k heap. HNSW reads persisted node records point by point and is maintained incrementally by document writes (insertion, replacement and deletion touch only the visited nodes and write only changed nodes plus the manifest, never a rebuild proportional to the collection; an untrustworthy graph is repaired by a rebuild instead of failing the write, as described in [vector index publication](vector-index-publication.md#hnsw-write-maintenance)); IVFFlat reads persisted membership prefixes. Approximate paths expand candidates deterministically within the configured cap and exact-rerank selected source rows. An HNSW search for `n = LIMIT + OFFSET` rows collects the larger of `ef_search` and `64 * n` candidates, at most `CASSIE_ADAPTIVE_CANDIDATE_MAX`. With `m = 2` the query doubles that window within the same cap so it can visit a longer segment of a chain or ring. It ranks them by the stored vectors and reads only the rows that can be among the `n` nearest, that is `n` rows and those whose distance is equal within the rounding of the stored vectors. Each ANN candidate batch carries its persisted source generation, which is fenced before, during, and after reranking. A missing row, malformed or dimension-invalid vector, or generation change labels the attempt `concurrent-source-change`, discards all attempted-path rows and metrics, and executes the exact controlled path once. Equality filters over eligible scalar indexes use the [filtered vector contract](vector-filtered-search-contract.md) (bounded exact rerank of the scalar-index subset, or adaptive filtered ANN windows with the 0.90 recall floor that never return an underfilled page); other structured filters and transaction overlays use an explicitly diagnosed exact fallback; candidate exhaustion produces an exact fallback or resource error rather than silent truncation.

Exact vector ordering over a plain table (`SELECT <any projection> FROM t [WHERE <supported filter>] ORDER BY <vector column> <-> <query>` with `<=>`, `<#>` or `vector_distance(<column>, <query>)` equally accepted, optionally `DESC`, then `LIMIT n [OFFSET m]`; no joins, grouping, window functions or DISTINCT) is not proportional to the table. Cassie streams the table in pages of `clamp(1 MiB / (512 * dimensions), 1, 256)` rows, keeps a bounded heap of the best `n + m` candidates ordered by distance and then storage identity, fetches only those rows by key, and lets the ordinary filter, ordering, offset, limit and projection phases run over them. Peak accounted query memory is bounded by the page in flight (about `page rows * dimensions * 512` bytes), the heap (`n + m` entries of a few dozen bytes plus the row identity), the `n + m` fetched rows (about `64 * dimensions` bytes each plus row overhead) and a fixed allowance, with no term in the number of rows scanned. A 2,000-row, 384-dimension fixture peaked at about 0.26 MB where the whole-table conversion it replaces charged about 216 MB (about 108 KB per row). The selection declines to the generic scan, which returns the answer or diagnostic it always did, when the session has uncommitted changes to the table, the filter is not a supported prefilter, a stored vector is malformed or has another dimension, an under-filled result would have to include rows without a vector, or `n + m` exceeds the adaptive candidate maximum. It serves heap and `USING columnar` tables. [`exact_vector_cost.rs`](../tests/vector_embeddings/vectors/exact_vector_cost.rs) holds the brute-force equivalence (ties, L2, cosine, inner product, filtered, descending, offset), peak-bound, just-below and just-above budget, and cancellation checks.

On heap (row-blob) tables the exact scan decodes the stored `VECTOR` field straight from the row blob into an `f32` buffer (`src/midge/row_blob/vector_field.rs`) instead of building one JSON number per component, and charges query memory for the buffer it holds (4 bytes per component plus the row identity), in pages of `clamp(1 MiB / (4 * dimensions + 256), 1, 256)` rows. A supported filter decodes the other fields without the vector. Results, ties, rows without a vector and diagnostics are those of the JSON-decoding path, which still serves `USING columnar` tables, vector fields that are not a declared `VECTOR` column, and filters that reference the vector column. `exact_vector_cost.rs` checks the scan-page peak against the packed-component bound and a query-memory budget the JSON footprint could not meet.

ANN candidate sufficiency is checked before applying OFFSET against the smaller of the
requested limit-plus-offset window and the validated indexed-vector count. If candidates cannot
fill that window, `candidate-exhausted` selects the controlled exact path. Rows without vectors
do not inflate this count. The discarded ANN attempt contributes no successful ANN execution,
read, or rerank diagnostics.

REST vector search applies the same per-query retained-memory budget to embeddings, candidate
state, normalized data, cached-result copies and output rows. Reservations precede retained
construction and survive until their values are consumed; failed attempts release them and return
no partial result. Optional result-cache insertion can be skipped when its extra copy would
exceed the remaining query budget.
Accounting includes simultaneously live raw and decoded normalized vectors, owned query-cache
keys, JSON tree-node and vector backing capacity, and JSON conversion buffers. JSON decode
estimates conservatively bound allocation before parsing; they do not describe process RSS.
Shared ANN adapters also reserve binary manifest decode growth, sparse membership-tree nodes
and simultaneous identity copies before constructing them. Binary and JSON decode bounds
require requalification when their decoder or backing-container allocation strategy changes.
`CASSIE_MAX_RESULT_ROWS` applies to actual REST vector output, including cached results. A larger
requested limit is allowed when the eligible output remains within the configured row cap.

Descending vector-distance queries use exact scoring rather than nearest-list IVFFlat
probing. Vector top-k preserves the identity projection's own output alias independently of
the score alias; zero-limit SQL queries retain vector dimension validation. REST vector search
also preserves a requested zero limit after index/provider compatibility validation.
The empty REST path builds only catalog-derived result descriptors, which remain planning
metadata outside the materialization budget; it performs no embedding, candidate, or cache work.

Retained HNSW release rows at 10k, 100k, and the declared upper scaling fixture compute exact
top-k membership outside the timed region and record recall, the immutable 0.90 floor, top-k,
dimensions, metric, fixture seed, and every graph parameter alongside latency, reads, candidates,
memory, workers, and fallback evidence. Complete-artifact validation rejects missing fields, a
weakened floor, or sub-floor recall.

Retained IVFFlat release rows use the bounded list, probe, training-sample, seed, and filter matrix
in [IVFFlat Release Evidence](ivfflat-release-evidence.md). Exact top-k comparison is outside the
timed region. Artifacts record the complete configuration alongside recall, latency,
membership-prefix and point reads, candidates, memory, workers, and fallback diagnostics;
validation rejects configuration drift or recall below 0.90.

Hybrid retrieval combines persisted text and structured candidates before exact final scoring under the shared query memory and cancellation controls. It reports candidate counts, final row fetches, and fallback reasons, and `EXPLAIN ANALYZE` adds `hybrid_fallback=<reason>` when it leaves the indexed path. A tenant equality filter over an eligible scalar index restricts the persisted postings to the scalar-index subset and ranks exactly that candidate set, without the exact row scan ([filtered vector contract](vector-filtered-search-contract.md)).

Remote embedding providers expose controlled document and query methods. Each request, retry, and backoff observes cancellation and clamps its transport timeout to the remaining query deadline. Provider success and error bodies are bounded by `CASSIE_EMBEDDINGS_MAX_RESPONSE_BYTES` (default 8 MiB), declared oversized bodies are rejected before reading, chunked bodies stop at the limit plus one byte, and propagated provider-error excerpts are control-free and capped at 1 KiB. These controls establish Cassie's protocol behavior and deterministic local contract evidence, not the availability or latency of third-party services.

### Unique checks and staged rows

`INSERT`, `UPDATE` and `ON CONFLICT` find the owner of a unique key with one lookup of its storage reservation and one lookup among the transaction's staged rows. This covers primary keys, `UNIQUE` constraints and unique scalar indexes, including composite, partial and expression indexes. The size of the table and the number of rows staged before do not add to the cost. Stored, staged and new rows are compared by the key that storage reserves, so `1.5` and `1.50` are one `NUMERIC` value in all three.

A check reads the table's stored rows in two cases:

- Storage holds no reservations for the rule yet, for example because the same transaction created it on a table that already had rows.
- A `NULLS NOT DISTINCT` constraint checks a NULL that nothing has reserved. Earlier builds did not reserve every such NULL.

The versions of a transaction's staged rows share every row that they have in common. A statement, savepoint or read does not copy what was staged before it, so publishing a statement costs as much as the rows it changed. Each version still charges query memory for all of its rows, because any version can be the last one to keep a row alive.

**Savepoint claims (#2038).** A savepoint marks the transaction's row and unique-key claims together. It shares the preceding claims and charges the slot, name and shared segment overhead to query memory. Rolling back normally releases only the claims added after the mark. If a claim was released separately, recovery checks both ownership sets before restoring any claim. Releasing a savepoint drops its mark and combines unshared changes.

### Index maintenance and schema changes

- **Column changes (#2051).** `DROP COLUMN` and `RENAME COLUMN` rebuild only the
  scalar and time-series indexes that name the column, as a key, in `INCLUDE`, in the
  condition or in an expression. `CREATE INDEX` reads and writes 5,000 rows at a time,
  so its memory does not depend on the size of the table, except for one count for each
  bucket of a time-series index. A unique index finds a duplicate while it is built, and
  a failed build leaves nothing. An index that queries already use is replaced in one
  transaction, which holds all entries of that index.
- **Type changes (#2095, #2359).** `ALTER COLUMN ... TYPE` replaces the rows in one
  commit, and the time follows the number of rows.
- **Dropped tables (#2037).** The rows and index entries of a dropped table are deleted
  5,000 keys at a time. Commits to other tables continue between and during these
  steps. After a restart the cleanup goes on with what is left.
- **`COPY` (#2048, #2701).** An acknowledged autocommit load requests a planner
  statistics refresh when a table has more than twice the rows that the current
  estimates were built from, or when estimates are missing. COPY maintains the
  indexes and advances any known planner row count with the committed rows. The
  planner uses the known row count and its usual fallbacks while statistics are
  pending. One worker combines requests for the same table and reads the rows
  from a single committed snapshot outside the table write gate. It publishes
  in-memory hints only while the snapshot still describes the current table.
  A busy or full refresh queue cannot delay COPY. Fresh work can be requested on
  a later batch, and startup handles missing or out-of-date persisted hints.
- **Commits of a projector batch (#1350).** Each native commit is handed between storage
  threads, which costs the writer milliseconds when all cores are busy. A replay batch
  and a direct document write therefore publish the hashes of the table in the commit
  of the rows: current hashes up to 512 rows, and above that the stale state with the row
  count. The existing rows are read and hashed before the write takes the lock that
  keeps the other writers of the database out; under it only the written rows are. The
  pending marker stays for the work after the commit when an earlier marker exists or
  the hashes cannot be prepared. A rollup that is the only one of its source removes the
  refresh marker of the source in its own commit. A batch on a table with one rollup
  makes two commits.
- **Scans of a time-series read (#1350).** Each storage scan opens every file of its
  range again and decodes its index, so its cost grows with the table. A read of one
  partition looks up the counts of up to 32 buckets by key and reads its index entries
  in one scan per 4,096 entries. A page of 128 rows makes one scan instead of three.
- **Time-series counts (#2079).** A read checks the number of rows of the buckets that
  it needs. With a partition these are the buckets of that partition in the time range.
  Without one, the read goes from partition to partition and leaves out the buckets
  before and after the range. The total over all buckets is compared by reads without a
  range and at startup.

## Time-Series, Graph, and Column Batches

- **Time-series pages (#1350).** A query that orders by the timestamp of the index, ascending, before any other key, and has a `LIMIT`, reads the start of its range when it reads one partition. It fetches 128 rows, or as many as `OFFSET` and `LIMIT` ask for, up to the end of a group of equal timestamps. When too few of them match the filter, it reads eight times as many, and then the whole range. A read that would cover more than a quarter of the entries of the range is replaced by one of the whole range, so that the short reads stay cheap next to it. A short read that meets a group of equal timestamps longer than itself goes on through the whole range. The number of entries is known per bucket only, so a range that ends early in its bucket, with a filter that matches almost no row, can cost about twice one read of the range. A filter that fails on a row past the page raises no error, because that row is not read. A read that stops early still checks the generation of the index, that a bucket has a count and no more entries than it, and that each entry has its row. It cannot notice an entry that is missing from the index. Reads of the whole range and the startup audit compare the complete counts.
- Time-series queries use ordered partition/timestamp bounds and point-fetch candidate rows. Without a partition equality, each partition that has a bucket in the range is read within the bounds, so entries outside them are not read. An index read that exceeds the query memory budget is abandoned for the row paths. FLOAT zero partition equality conservatively scans the selected timestamp range across partitions because stored signed-zero spellings differ; authoritative SQL residual filtering preserves equality under the same query controls. Nonzero partition values retain narrowing. Unsupported shapes use a labelled row fallback.
- Column-batch execution uses typed vectors, validity and selection vectors, segment summaries, and streaming aggregates. Its canonical derived layout is a little-endian `CBM1` manifest plus separate `CBR1` row-ID and `CBC1` field chunks. Manifest publication is atomic, segment IDs are immutable, revisions fence chunk generations, and row ranges are stable and half-open. SHA-256 protects every required chunk. Codec tag 5 identifies ALP and tag 6 identifies FSST; both manifest codec versions are 1. Unknown codec tags or versions fail closed instead of entering a compatibility reader. A missing, corrupt, stale, unsupported, or over-limit required chunk aborts the complete accelerated attempt and selects authoritative rows; partial accelerated results are never returned.
- Column scans follow summary pruning, predicate-chunk reads, a selection bitmap, requested projection-chunk reads, and selected-value materialization. Dictionary projection chunks validate their complete framing, dictionary, and index stream while allocating scalar values only for selected positions. Supported encoded predicates are conjunctions of equality, range, `IS NULL`, and `IS NOT NULL`, with executor rechecking for exact SQL semantics. Unrequested chunks receive no reads or decodes. Transaction overlays, grouped aggregates, joins, unsupported expressions, and semantics without an exact proof use the row path.
- Codec selection is deterministic and automatic. Plain fixed-width or bounded variable-width encoding is the baseline. Boolean and null bitmaps, constant values, typed RLE, sorted dictionaries with bit-packed indices, checked 128-value frame-of-reference blocks, FSST UTF-8 symbol streams, and ALP decimal-scaled float blocks are eligible. FSST uses at most 256 deterministic symbols and a bounded 64 KiB UTF-8 symbol table. Its selective decoder validates the complete table, value framing, symbol indices, decoded sizes, and UTF-8 stream while allocating strings only for selected positions. ALP considers finite values at deterministic decimal scales, requires exact IEEE-754 bit reconstruction, and falls back to plain for non-finite values, signed zero, overflow, or non-exact representations. A codec must save at least `max(32 bytes, 5% of the complete plain representation)` and ties prefer lower decode complexity. Constant chunks require identical encoded scalar bytes, preserving signed zero in float and complex values. Recreate a column index built with the earlier semantic-equality constant selector to recover altered signed zeros from authoritative row values; existing chunks are not rewritten by this selection fix. Temporal values remain string-backed and complex values remain bounded plain. Summaries and encoded predicates compare `DATE`, `TIMESTAMP` and `TIMESTAMPTZ` values by time, not by text, so years before 1 and after 9999 prune correctly, and unfiltered `MIN` and `MAX` of `DATE` and `TIMESTAMP` come from summaries. Summary version 2 marks summaries ordered that way; startup rebuilds older ones, and until then their reads use rows. The first start after that upgrade therefore rebuilds every column index, reading each indexed table, and takes longer for large tables. A column index that cannot be rebuilt does not stop startup: its reads use rows, `pg_catalog.pg_maintenance_debt` records it as `column_batch`, and the next start and write of the table try again. Cassie does not layer LZ4 or Zstd over Midge compression.
- Accelerated aggregates validate maintenance state, source generation, manifest and summary versions, field coverage, source counts, and every required segment before publishing success metrics. Summary-only aggregation remains valid for eligible unfiltered queries. Filtered ungrouped `COUNT`, `SUM`, `AVG`, `MIN`, and `MAX` may execute over encoded numeric streams and a selection bitmap only when exact row-path semantics are proven. Reasons including `maintenance_pending`, `generation_mismatch`, `metadata_format_mismatch`, `summary_format_mismatch`, `summary_missing`, `summary_checksum_mismatch`, `numeric_summary_requires_rows`, and `typed_summary_requires_rows` select the exact row aggregate.
- Rollup or time-bucket substitution requires a planner proof of equivalence.

Time-series index records and column metadata and summaries are latest-only derived sidecars. Startup audits their version, generation, counts, checksums, and source membership as applicable and rebuilds the complete sidecar when state is missing, malformed, old, or inconsistent. Cassie does not read incompatible derived formats through a compatibility branch; authoritative Midge row records remain the recovery source.

**Heap column index writes (#2050).** The row commit records up to 256 changed
row IDs in a versioned column debt entry of at most 64 KiB. Contiguous commits
merge that coverage while they share a relation and schema identity. Maintenance
reads the previous manifest and the changed ranges. An eligible delete can merge
its range with one adjacent range that fits the target segment size. Publication
writes the replacements and deletes the exact superseded chunks in the same
transaction, preserving chunks for readers with older snapshots. The transaction
checks the source generation, schema, index definitions, previous manifests and
observed debt before making the replacement set visible and clearing the debt.
Missing or incompatible coverage, including old debt entries, uses an exact
rebuild with the same generation and debt checks. Recovery still audits old orphan
keys at startup. The column metrics report manifest bytes separately from chunk
reads and chunk bytes on successful incremental publication.

Adding, dropping or renaming a column leaves every full-text, time-series and vector index current. The startup repair of a time-series or `IVFFlat` sidecar is admitted against the query memory budget. A check or repair that the budget refuses does not stop startup: the index is left unused, so that queries read the rows, and `pg_catalog.pg_maintenance_debt` and a warning name it (`time_series_repair:<index>`, `ivfflat_repair:<column>`). Writes do not maintain a time-series index that is behind its table. Drop and create the index again to use it. A larger `CASSIE_QUERY_MEMORY_BUDGET_BYTES` does not help a large table: the repair is one transaction, and a transaction may hold at most 64 MiB. Every other repair error still stops startup. `RESTORE` checks the time-series indexes of an image in the same way: the data is restored, and an index that the budget refuses is left unused and named.

**Heap column index startup (#2041).** Startup verifies each derived heap column index against one snapshot of its owning database family. It compares ordered source rows with one decoded segment at a time. The cursor has bounded read-ahead and decodes one source row at a time. The schema and manifest are charged separately. A valid checksum alone cannot prove equality to the heap. Unexpected active keys trigger repair. Obsolete revisions are removed in generation-fenced batches of at most 64 keys. The `column_batches.startup_validation` metrics report rows, segments and peak workspace charges. The Tier 5 `startup_column_validation` benchmark compares fixed-width fixtures at 1,000 and 100,000 rows.

## Graph Reads (v0.6.0 fast reads, #1253, #1254, #1259)

Mapped property graph reads (`GRAPH_TABLE`) expand lazily from a frontier over the
transactional indexes the product already maintains. There is no derived adjacency
sidecar, certificate or verifier: the source tables are the only authority, and the
indexes consulted are the ones every indexed SQL query already trusts.

### Access design

- **Vertex by key.** Every mapped key is backed by a primary key, unique constraint or
  non-partial unique scalar index on exactly the key columns (enforced by
  `CREATE PROPERTY GRAPH` and guarded against drops). A vertex is fetched with an
  equality scan on that unique scalar index (`scan_scalar_index_controlled`) followed by a
  point read of the row it names.
- **Incident edges.** The edges leaving or entering a vertex are fetched with an equality
  scan on an ordinary non-partial, non-expression scalar index of the edge table whose
  leading columns are the endpoint columns (source columns for outgoing, destination
  columns for incoming, both for undirected), followed by point reads of the named rows.
  Any trailing index columns must be provably `NOT NULL`, because scalar indexes omit
  rows with NULL suffix components. Otherwise that mapping uses the exact fallback.
  Every candidate row is re-checked against the exact key comparison before use.
- **Start vertices.** When the start vertex pattern (an anchored end pattern, which would
  need a backward search, is not implemented) has an inline predicate that is exactly a conjunction of `key_column = constant or
  parameter` terms covering the whole key of a mapping, the start set is fetched with point
  lookups. Any other predicate shape, an unconvertible constant, or a partial key reads the
  start vertex mapping exactly, as before. Predicates containing other terms are never used
  to prune, so evaluation errors of the exact path cannot be lost.
- **Dangling edges.** An incident edge is used only when its far endpoint exists in the
  statement's view; this costs one counted vertex fetch per incident edge.
- **Fallback, per mapping.** An edge mapping that has no usable index on a needed endpoint
  side is read in full for the statement through the ordinary statement scan and indexed in
  memory by endpoint key. A partial neighborhood is never returned. Vertex mappings are
  always fetched through their unique key. The reason is named in `EXPLAIN`:
  `no_endpoint_index`, or the statement forcing the exact path.
- **Exact switch.** `Cassie::set_graph_exact_reads(true)` (a runtime control, not a SQL
  setting) forces every mapping onto the exact full read of the previous implementation. It
  exists so tests compare both paths on the same data and is the escape hatch for
  operators.
- **`graph_weighted_paths`** (#1258, #1268, #1355). Validation must reject an invalid weight
  on any graph-visible edge of a selected mapping before search. For a row-authoritative
  mapping with a signed integer weight, an index of the form
  `CREATE INDEX name ON edge_table ((1)) WHERE weight IS NULL OR weight < 0`
  supplies only invalid committed candidates in the statement's snapshot. The constant key
  covers a missing or NULL weight. Point reads recheck each candidate's edge key, weight and
  endpoints in the statement view. Committed indexed validation work is bounded by the
  index seek and candidates. Explicit transactions, pending changes on the edge relation,
  validation fields requiring quoted storage labels and other mappings without proven
  coverage, including exact `NUMERIC` weights, use the controlled fallback scan. The fallback decodes only edge keys, endpoints and weights
  and costs O(selected edges). A statement whose read path cannot stream
  (`parallel_scan_workers` above 1) materializes the mapping through the controlled read
  with accounted O(E) memory and can fail with `54000`. Endpoints of invalid candidates
  resolve through vertex-key indexes or the keys of a full read when a vertex mapping has
  no index. Endpoint-reference errors (`42704`) retain precedence over validation (`22023`).
  The search then expands
  only the vertices it visits over the lazy indexed store: the incident edges of a visited
  vertex are fetched through the endpoint index (or the per-statement full read of an
  unindexed edge mapping, recorded by `graph_full_rows`), and each edge's weight is read from
  its row when the edge becomes known. Search reads are therefore bounded by the visited
  neighbourhoods, O(sum of d over visited vertices) with at most `max_hops` levels,
  independent of the number of unrelated edges. Retained memory: the visited vertices,
  edges, weights and the `k` best candidates (accounted against the query budget), plus the
  vertex key set only when a vertex mapping has no key index. With
  `Cassie::set_graph_exact_reads(true)` the previous load-validate-search over the fully read
  mappings is used unchanged, so tests compare both paths. Counted-read, own-write and
  oracle-equivalence tests for both paths are authored in
  [`lazy_reads.rs`](../crates/cassie-e2e/tests/graph_weighted/lazy_reads.rs),
  [`transactions.rs`](../crates/cassie-e2e/tests/graph_weighted/transactions.rs),
  [`variants.rs`](../crates/cassie-e2e/tests/graph_weighted/variants.rs) and
  [`cost_curves.rs`](../crates/cassie-e2e/tests/graph_weighted/cost_curves.rs).

### Integrity model

Rows, their scalar index entries and unique reservations are key prefixes in the
database's single Midge column family, written by one read-write transaction. Midge
documents (`docs/transactions-and-mvcc.md` of `cntryl-midge` 0.5.2) that all operations of
a commit become visible atomically, that a commit is one WAL `TxnBatch` frame that recovery
applies all-or-nothing, that a transaction reads a fixed snapshot taken at its start, and
that a transaction is scoped to one column family. These are the only engine guarantees the
graph read relies on: an indexed read therefore sees an index entry if and only if the row
version it names was committed in the same snapshot.

- **Statement view.** Index scans and point reads take the statement's data snapshot when
  the statement has one (`begin_database_readonly_tx`), so edges, vertices and their index
  entries come from one snapshot. Repeatable-read sessions additionally require the index
  to be visible in the transaction's catalog snapshot (`transaction_index_visible`); an
  index that is not selects the exact path for that mapping.
- **Own writes.** A transaction's uncommitted writes live in the session overlay, not in
  the engine. The existing index read paths decline when a table has session changes
  (`src/executor/execution/index_read.rs:175`, `src/executor/scan.rs:306`). The graph read
  merges the overlay itself: committed index hits whose row id has a pending change are
  discarded, pending upserts are re-checked against the key, and every pending change of the
  table is examined once per lookup. Savepoint rollback and statement forks are exact
  because the overlay is read through `collection_changes_matching`.
- **Concurrent writers.** A reader keeps its snapshot. A concurrent committed write is not
  visible to a running statement or repeatable-read transaction.
- **In the model:** committed rows and indexes written by Cassie, process crash and
  restart (Midge recovery is all-or-nothing), rollback, savepoints, snapshot isolation.
- **Out of the model:** arbitrary storage corruption, for example a flipped or deleted
  index entry with an intact row. This is exactly the model of every indexed SQL query in
  the product (`WHERE indexed_col = $1` is equally wrong in that case); graph reads add no
  separate defence and no claim of detecting it. Operators repair indexes with the existing
  rebuild commands.

### Read bounds

Reads are counted, never timed. Counters: `graph_index_entries` (scalar index entries
returned), `graph_row_fetches` (point row reads), `graph_full_rows` (rows of a full mapping
read), `graph_overlay_changes` (pending session changes examined), `graph_cache_hits`,
`graph_validation_rows` (weighted validation rows examined), `graph_edges_admitted`
(distinct edges that entered a traversal, far endpoint existing), `graph_neighborhoods_expanded`
(vertex-side neighborhood expansions of the lazy store) and the per-statement
`graph_frontier_peak`. The weighted validation counters distinguish sparse index probes and
full scans. The fallback scan decodes only edge keys, endpoints and weights. The
`cassie_graph` reference constructors use
the unique key index of the mapped table and fall back to a table scan only without one.
The cost-curve fixtures (degree, depth, hub skew, ten-fold disconnected growth, weighted
validation against a fixed search neighbourhood) assert these counters in
`tests/graph_table/cost_curves.rs` and `tests/graph_weighted/cost_curves.rs`; no row is a
timing.

- **Indexed expansion of one visited vertex:** O(d) index entries plus O(d) row fetches
  (edges) plus at most d far-endpoint lookups, where d is the number of incident edges of
  that vertex in the selected mappings and direction. This does not depend on the total
  number of edges. With pending own writes: plus the number of pending changes of the
  table.
- **Whole traversal:** O(sum of d over visited vertices), where a vertex is visited once per
  statement because neighborhoods and vertices are cached for the statement.
- **Shortest selectors:** for each start vertex, an edge pattern with the lower bound m
  follows one reachable edge at most `k * (m + 1)` times, and twice that when it is
  undirected, independent of the number of paths. `ANY SHORTEST` has k = 1. The
  [graph contract](graph-v060-contract.md#path-modes-and-selectors) names the shapes that
  still enumerate every path.
- **Weighted search:** with integer weights, a path is not extended once it costs more than
  `max_cost` or the k-th best result. NUMERIC weights are searched in full.
- **Start set:** anchored: O(|keys|) lookups; otherwise O(rows of the start mapping), read
  exactly. A pattern whose start is not anchored is not claimed O(degree).
- **Fallback mapping:** O(rows of the edge mapping) once per statement, stated separately
  and recorded by `graph_full_rows`.
- **Repeated evaluation (`LATERAL`):** neighborhoods, vertices and fallback mappings
  fetched by one outer row are reused by the following rows of the same statement, so N
  outer rows reading overlapping neighborhoods cost at most the union of those neighborhoods.
  Cached rows are accounted against the query budget and released at statement end.
- **Pushdown into traversal.** Only the inline start anchor is used, because it is part of
  the pattern: selecting the start vertices by key equality returns exactly the vertices the
  predicate accepts, with the same labels, multiplicity and ordering (results are totally
  ordered by key, not by enumeration). Outer `WHERE`, `LIMIT` and `ORDER BY` are not pushed
  into traversal: a selector ranks within start/end pairs and the pattern `WHERE` runs after
  selection, so stopping early would change which ties or shortest paths are kept, and
  filtering early would hide evaluation errors the exact path raises.

### Observability

`EXPLAIN` names, for each `GRAPH_TABLE`, the access path of every mapping in the plan line
and as a `graph` node of the structured plan: `graph_table=<graph>
vertex[<alias>]=point_lookup(index=<name>),start=anchored|scan edge[<alias>]=indexed(index=out:<name>|in:<name>)`
or `exact(reason=no_endpoint_index|no_key_index|exact_reads_forced)`. `EXPLAIN ANALYZE`
appends `graph_reads=index_entries:N,row_fetches:N,full_rows:N,overlay_changes:N,cache_hits:N,validation_rows:N,frontier_peak:N,edges_admitted:N,neighborhoods:N`
for the statement, where `cache_hits` is the reuse across `LATERAL` rows. The structured
plan's analyze block does not carry the graph counters; the text plan and the
`read_paths.graph_*` runtime metrics do.

### Implementation notes

- The scalar index scan and the point row read both open their transaction through
  `begin_database_readonly_tx_for`, which returns the statement's captured data snapshot
  whenever the statement has one (`src/midge/adapter/transactions.rs:939`), so an index
  entry and the row it names come from one snapshot. Neither merges the session overlay;
  `src/executor/execution/graph_table/lazy.rs` does, per lookup.
- A lookup never trusts the index alone: every row it returns is re-checked against the
  exact key comparison of the exact path, and a constant that is NULL or not representable in
  the key type reads the mapping exactly.
- Edges are ordered by key inside a neighborhood and results by the documented path order,
  so enumeration order is not observable.

### Resources

Frontier, visited vertices, fetched rows, cached neighborhoods and result paths are accounted
against the query budget (`54000` on exhaustion). Cancellation and deadlines are checked at
every index scan, row fetch and expansion and return no partial rows. The graph result is
still materialized completely before the first page is emitted.

## Graph benchmarks

Mapped property graphs have benchmarks at tiers 1 to 3. Each fixture maps ordinary tables that
are loaded with `INSERT ... SELECT`, and every query result is checked against an independent
Rust computation of the expected cardinality. The graph workload family `graph` is a required
workload family again. These benchmarks establish that the workloads run and that their
results are correct. Five-sample local release-profile observations and raw
artifacts are recorded in [graph qualification](graph-v060-qualification.md).
Several timing rows failed quality; command success or correctness must not be
read as a gate-quality latency or capacity claim.

| Scenario | Owner | Workload | Fixture |
| --- | --- | --- | --- |
| `perf.kernel.graph_path_value` | `tier1_hotpath_graph_paths` | Build the `graph_path` record of 16 three-edge paths and validate it. | Kernel, no storage |
| `perf.kernel.graph_path_order` | `tier1_hotpath_graph_paths` | Compare neighbouring paths in the total path order. | Kernel, no storage |
| `perf.kernel.graph_key_normalization` | `tier1_hotpath_graph_paths` | Encode a five-type key tuple as `graph_key_part` records and decode it back. | Kernel, no storage |
| `perf.graph.binding.64` | `tier2_subsystem_graph` | Bind four representative `GRAPH_TABLE` patterns (one hop, bounded, unbounded `ACYCLIC`, path projection). | 64 vertices, 128 edges, memory storage |
| `perf.graph.one_hop.64` | `tier2_subsystem_graph` | One-hop expansion from one vertex. | same |
| `perf.graph.bounded_expansion.64` | `tier2_subsystem_graph` | `{1,3}` expansion from one vertex. | same |
| `perf.graph.weighted_paths.64` | `tier2_subsystem_graph` | `graph_weighted_paths` for three paths with named arguments. | same |
| `perf.graph.authorization_reachability.100k` | `tier3_system_graph` | Documents reachable by a user through at most one membership edge and one grant. | 20,000 principals, 20,000 resources, 40,000 memberships, 20,000 grants (100,000 mapped rows) |
| `perf.graph.hierarchy_ancestry.100k` | `tier3_system_graph` | All ancestors of the deepest node with `+` and `ACYCLIC`. | 50,000 nodes, 49,999 edges (99,999 mapped rows) |
| `perf.graph.friends_of_friends.100k` | `tier3_system_graph` | `{2,2}` expansion from one person. | 30,000 people, 70,000 edges (100,000 mapped rows) |
| `perf.graph.weighted_routes.100k` | `tier3_system_graph` | Three cheapest simple routes within four hops. | the shared social graph: 30,000 people, 70,000 edges (100,000 mapped rows) |

The tier 3 fixtures use memory storage, a 2 GiB native storage budget with a 512 MiB memtable
(separate from the query budget), and the 64 MiB analytical query-memory profile described
above. Rows are written through the document write path in batches of 1,000.

**Scale.** The three `GRAPH_TABLE` scenarios map about 100,000 rows and run under the
64 MiB profile. Their edge tables carry ordinary indexes on the endpoint columns and their
start vertex is fixed by key, so the plan reads neighborhoods through those indexes (see
[Graph Reads](#graph-reads-v060-fast-reads-1253-1254-1259)); the owner reads the access path
from the `EXPLAIN` graph node and records `graph_table_indexed_read` with
`graph_access_path_source=reported`. Without endpoint indexes the same queries read the mapped
tables in full and exceeded the 64 MiB budget (`54000`) from about 30,000 mapped rows.

**Weighted routes at 100k.** The registered Tier 3 scenario shares the friends-of-friends
fixture at 100,000 mapped rows and uses a 64 MiB query budget. It retains the full validation
scan as a sentinel and uses indexed neighbourhood search. The owner classifies expansion
from counted index entries and full rows (`graph_access_path_source=counted`). Earlier noisy
timing is retained in the [qualification record](graph-v060-qualification.md#benchmarks-and-measured-limits-1260).

The product runner also offers an opt-in disk comparison for [#1355](https://github.com/cntryl/cassie/issues/1355).
Both arms load and reopen the same 30,000 vertices and 70,000 edges. The sparse
invalid-weight index is present during the indexed arm's load so the fixture pays its
maintenance predicate cost. All weights in the timed fixture are valid. The runner retains
the original rank-and-cost SQL and checks complete ranked paths and per-edge costs once
outside the timed queries. After five warmups,
the runner records 100 alternating query pairs with result caching disabled, the validation
and search phases, the observed load time and acknowledged document counts, and whether
indexed p95 is at most 100 ms. After publishing the timing results, the runner adds one
negative edge between two new disconnected vertices in each disposable store. It repeats
the timed SQL and requires SQLSTATE `22023` from both arms, recording their outcomes in
`weighted_validation_disconnected_control.json`. Set
`CASSIE_BENCH_GRAPH_DISK_VARIANT=paired_weight_validation`, `CASSIE_STORAGE_MODE=local`,
`CASSIE_BENCH_PRODUCT_PROFILE=full` and `CASSIE_BENCH_PRODUCT_OUTPUT_DIR` to run
`tier3_product_graph` and write `weighted_validation_pair.json`. The standard product
invocation continues to run the full-scan sentinel.

Run one owner with, for example,
`cargo bench --locked --bench tier2_subsystem_graph -- --profile smoke`; a smoke run is
a diagnostic and not a gate.

## Storage Layout and Amplification

Query-hot Cassie records use the `cassie-midge-layout-v1-0.1.0` baseline. Hot keys use compact family tags and persistent numeric object identifiers. Names and JSON wrappers are reserved for low-frequency catalog or operational metadata.

Fresh materialized-projection versions write output rows and their row hashes in transactions of at most 1,000 rows, independent of the 256-row integrity range-segment size. The owning database family is flushed after every committed row batch so large rebuilds cannot accumulate write pressure behind the fixed storage response deadline. Range and root hashes commit in one final transaction only after every row batch is durable, and projection write-flush metrics include that final publication transaction. Projection metadata activates the version only after the root is available. A failed partial build remains unpublished; an explicit retry drops the incomplete output collection before rebuilding it.

Golden fixtures own ordering and round-trip behavior for rows, scalar indexes, full-text postings, vectors, time-series entries, and column batches. The baseline fixture must show at least a 25% reduction in total query-hot key/value bytes from the fixed pre-change fixture.

Mutation benchmarks report logical mutations, Midge writes, bytes, index maintenance, and derived-state publication. Duplicate replay and no-op updates must not rewrite unchanged hot records. Amplification limits are contract assertions tied to workload shape, not elapsed time.

Column-batch mutations target stable half-open row-ID ranges. A segment targets
`segment_size`, may grow to `2 * segment_size`, and splits at the median when it overflows;
the left half retains its segment ID and the right half receives a new ID. One-row DML
rewrites one segment, or two only when it causes a split. Empty segments extend an adjacent
range and are removed without normal-path merging. Publication, debt fencing, restart
rebuild, and orphan cleanup must preserve exact row fallback under every failure.

## Cancellation and Parallel Work

Deadline and cancellation checks occur at batch boundaries and within scoring, joins, aggregation, sorting, graph traversal, provider retries, and operator switching. Internal parallel work acquires permits from one shared per-engine bound so concurrent queries cannot multiply configured worker counts. Ordered merges are deterministic and must not duplicate or omit rows. REST cancellation is acknowledged only after the controlled worker observes cancellation and finishes cleanup; dropping a request alone is not evidence that query work stopped.

Inside an operator loop, cancellation (an atomic load) is checked on every row or lane, and the deadline (a clock read) on the loop's first lane and then every 256 lanes, which is at most one batch. Work bounded by one row of such a loop (a key, a merged memory owner, one projected row) checks cancellation only and leaves the deadline to its loop. A deadline that passes during a wait is reported exactly: blocking waits end with a full check, and while a diagnostic test pause is attached every lane reads the deadline. Deadline checks are never amortized by call count across loops. Storage traversals keep their own interval: a sequential lane page and a scalar index traversal check cancellation on every row or entry and the deadline on the first and then every 64th.

REST and pgwire apply write-idle deadlines beneath their protocol implementations. `CASSIE_REST_WRITE_TIMEOUT_MS` and `CASSIE_PGWIRE_WRITE_TIMEOUT_MS` both default to 10,000 milliseconds; a peer that stops accepting output cannot retain a writer indefinitely.

## Correctness Test Workloads

Correctness tests prove semantics, error boundaries, resource admission, cleanup,
and recovery using the smallest input that reaches the intended boundary. They do
not measure throughput or enforce latency thresholds. Scaling, saturation,
repeated measurement, and endurance belong to the benchmark tiers below.

Lower configured limits before increasing fixture size. Keep a successful control
below a resource limit and a failing case above it, with the same no-partial-output
and recovery assertions. For example, 64 retained 512-byte values exceed a 4 KiB
budget; 50,000 source rows are unnecessary for that boundary. A 1,024-element
FLOAT8 ordered-set input has 8 KiB of payload before any container overhead.
These are fixture-size arguments, not claims that the pending aggregate families
currently implement their resource contracts.

Use execution-boundary synchronization for cancellation and concurrency. A large
dataset plus a timed sleep is not evidence that cancellation happened in the
intended operator. Existing cases using that pattern need a synchronized
replacement before their input is reduced; preserve their correctness assertions.
Timeouts bound hangs and protocol failures, not performance. A test that covers a
fixed production input limit may need an input at that boundary; document why.

Network fixtures retain their bound listener through server startup. Ordinary
wire cycles may coalesce frontend frames into one write; tests of fragmentation
must write their fragments explicitly. Authentication, TLS, actual listener
policy, admission, and protocol recovery remain production behavior under test.
Use `Cassie::new_in_memory_with_config` for ephemeral SQL/protocol fixtures. It
selects Midge's existing in-memory mode explicitly, independently of process-wide
storage environment variables; it uses the same SQL, catalog, and wire paths.
Persistence and restart cases continue to use local storage. Do not disable
security, skip tests, or relax assertions to reduce runtime.

Record test execution time separately from Cargo compilation time when reviewing
slow suites. Use those observations to reduce setup and fixture work; benchmark
owners supply performance evidence. The suite is not qualified as fast until
representative execution timings support that claim.

## Benchmark Tier Contract

Cassie follows the `cntryl-stress` Tier 1-6 taxonomy. Tiers 1-4 are the normal developer suite and the sum of their owner wall times must remain at or below 900 seconds. Tier 5 is the manual scaling and saturation suite. Tier 6 is the endurance suite.

| Tier | Measures | Cassie ownership |
| --- | --- | --- |
| 1 - Hot path | One production kernel | Binary `cassie-midge-layout-v1` row codec and `cassie-midge-layout-v1-0.1.0` key/layout baseline, canonical column scalar codec encode/decode, key encoding, predicate and value operations, tokenization and BM25 kernels, vector distances, top-k maintenance, and row serialization. Runtime, storage, async work, the SQL pipeline, synthetic stand-ins, `lexkey-v2`, and JSON row or key wrappers are excluded. Parameter binding and HNSW candidate search belong to Tier 2. |
| 2 - Subsystem | One subsystem operation | Parser, binder, planner, caches, physical operators, selective encoded column scans, posting merge, ANN candidate or probe selection, hybrid fusion, protocol codecs, and one projection write or replay batch over at most 2,048 rows. Full listeners, concurrency, and scale loops are excluded. |
| 3 - System | Embedded end-to-end behavior | Fixed-duration execution of one representative 100k case for each access-path family: relational/index, join, column analytics, full-text, exact/HNSW/IVF vector, hybrid, graph, time-series, lifecycle/startup, and short mixed load. Additional sizes and saturation loops belong to Tier 5. |
| 4 - Integration | A real external boundary | Authenticated loopback pgwire and HTTP servers with real clients, normally sharing a reusable 10k fixture. This tier owns persistent-connection simple and extended queries, portals, cancellation, HTTP operations, and protocol comparison. Client sweeps and sustained connection churn belong to Tier 5. |
| 5 - Scaling/saturation | Curves and limits | Query, retrieval, lifecycle, and transport owners over 10k, 100k, and 250k fixture classes, including column decode curves and one-row column DML amplification; clients at 1/2/4/8/16; and workers at 1/2/4. Large SQL, join, search, vector, hybrid, replay, rebuild, and concurrency cases belong here. |
| 6 - Soak/endurance | Long-lived stability | Three default scenarios: mixed query/ingest/retrieval over a 100k-row indexed fixture, pgwire/HTTP lifecycle over 10k rows, and concurrent pgwire ingest and indexed lookup against a growing local store seeded with 10k rows. Each scenario measures one hour by default. |

Crate benchmarks isolate one production kernel in Tier 1 and exercise a
distinct subsystem operation in Tier 2. Build reusable inputs and verify the
expected outputs before timing. Normalize batches by completed work in the
declared unit. For example, Tier 2 request accounting holds 128 reservations
concurrently against both a request budget and a shared budget. Its preflight
checks the exact peaks, refusal at the boundary and full release in both
trackers. Tier 1 measures a single reserve and release at a time.

The Tier 2 core and runtime benchmarks use a fresh request tracker after
preflight. After each timed batch, record the tracker's peak bytes across
repetitions of the same workload. This high-water mark is independent of
the completed operation count. Do not sum it or divide it by the batch size.

The [#1870 storage diagnostic](https://github.com/cntryl/cassie/issues/1870)
runs under **Bench Tiers 1–3** with `tier2` and `full`. The
`tier2_subsystem_storage` owner times six alternating pairs of fresh direct
lane and projected document cursors over one committed 2,048-row Midge
memory table. Both paths request 256 rows at a time under the same budget,
with the lane cache disabled. Independent reads before and after the pairs
check every ordered value, stored NULL, and document row ID. The unique
integer column checks lane ordering.

The separate `tier2-storage-heap-cursor-pairs.json` artifact retains every
duration, returned rows and pages, Midge scan counts, and peak request
accounting. It reports actual projected document entries and lane slots
from the exact read passes. An untimed pass counts successful Rust
allocator requests on the synchronous cursor caller thread, including
requested new sizes for successful reallocations. The benchmark binary
forwards to the system allocator and leaves counting disarmed during
timing. The receipt covers cursor work.

The #1870 engine and pgwire follow-up runs in **Bench Tiers 1–3** with
`tier=tier3`, `profile=full`, and `owner=tier3_system_typed_primitive` on native
Linux ARM64. It runs after the ordinary owner and Sales counter comparison.
The sidecar compares direct lanes and typed documents over the same committed
Sales and accounting queries through the embedded and Simple Query clients.
It checks every ordered result and records per-interface paired timing,
transport and conversion counters, separate Rust allocator requests, and
Midge scan evidence in `tier3-rowstore-transport-pairs.jsonl`.

The #1875 follow-up runs on the same explicitly named full Tier 3 dispatch.
After the existing owner finishes, the job builds the fixed locked benchmark
with `replay-benchmark-observation` in an isolated Cargo target directory.
That child runs only the finished-input comparison. Both arms use the same
binary and committed Sales and accounting fixtures, with separate memory
instances, 64 MiB request and shared budgets, and decoded-lane and result
caches disabled. Cold observation, the first opportunity to capture a complete
input, and warm reads are interleaved across three fresh trials. Every sample
checks the exact answer. The per-sample lookup and scan fields distinguish
warm replay from a bypass.

The `tier3-finished-heap-inputs.jsonl` receipt also retains separate untimed
typed work, retained and peak bytes, and the exact staged, rollback and
committed old/fresh snapshot controls. It records post-commit lookup misses
and evictions as separate events. The comparison uses memory storage and
serial query requests between transaction boundaries. Projector overlap,
pressure, and restart remain distinct qualification cases.

Keep Cargo target names stable. A material change to the timed operation or
unit starts a new scenario ID and baseline. Tier 3 stays in `cassie-e2e`,
where each relevant embedded access path exercises its contributing crates
together. A helper without a distinct system workload needs no Tier 3 target.

Tier 2 projection-replay samples use one shared Cassie runtime but consume separate, prebuilt empty projection lanes. Each timed batch therefore exercises the same 2,048-event production replay path from an equivalent source position without including fixture setup or accumulating prior samples' event history. Runtime evidence remains scoped to the shared runtime, and the gate continues to report one logical event per applied event.

The qualified [CBC1 Plain Boolean handoff](boolean-handoff-qualification.md)
removes the Boolean JSON/Value transport boundary only for the existing Plain
codec, retaining validated non-Plain fallback and the conservative admission
envelope. It uses the same six primitive workloads and profiles for actual
before/after evidence; conversion counts do not constitute allocation traffic,
and no speedup threshold or production-capacity claim is selected.

The [`tier3_system_typed_primitive` measurement owner](typed-primitive-profile.md)
compares the same nullable BIGINT/BOOLEAN relation across heap, authoritative
columnar and covering derived-column sources. Its six source/predicate cases
use an independent exact numeric/NULL oracle, cache off, one worker, query
2 GiB and native total 2 GiB/memtable 512 MiB. Private bounded trace collection
runs only in an untimed diagnostic pass; separate CPU samples are not canonical
benchmark timings. Carrier/admission counts are not actual allocation counts
or RSS, and absent typed events do not establish a typed success. No direct
reader rewrite or performance superiority is implied by this owner.

The `tier3_system_storage_modes` qualification owner uses a paired memory-mode
fixture: two 100k fact copies and two 1k dimension copies. Row-only, column-only
and mixed labels describe the query inputs, not isolated whole-database memory
footprints. Its explicit native profile is 2 GiB total Midge memory
with a 512 MiB memtable, forwarded through the published builder; the SQL query
budget uses the explicit benchmark-only `storage_modes_100k_2g` profile at
2 GiB for all ten cases. The 64 MiB attempt denied the eight-field full-row
result at 67,262,253 bytes and filtered aggregation at 67,114,230 bytes; its
partial narrow-projection measurement does not qualify the complete owner.
A subsequent 256 MiB attempt measured the full-row and narrow cases but denied
filtered aggregation at 268,437,309 bytes. Grouped-source collection retains
complete accounted JSON documents before filtering, and conversion buffers
overlap those owners; group count alone does not bound that retained input.
The [source-backed selected profile](https://github.com/cntryl/cassie/issues/1113#issuecomment-6880742926)
is a finite qualification envelope, not a claim that 1 GiB failed or that 2 GiB
is the minimum. It preserves SQL, fixture scale and native configuration; runtime defaults remain
unchanged. COPY setup uses at most 5,000 rows
per transaction and result caching is disabled. The optional controls apply to explicit and environment-selected memory
construction. Unset controls preserve native defaults and local/cloud opening
remains unchanged. This finite profile completed setup and all ten workloads at `c9f0d755` on
2026-11-14; measured results, environment and limitations are in the
[qualification record](v0.5-release-qualification.md). It is not inferred from
host RAM or a model judgment. The diagnostic default-native run observed a
12 GiB total budget with a 64 MiB memtable/flush threshold, then a COPY statistics
write-stall after 85,000 source rows had committed. Its aggregate memtable bytes
are not a per-column-family measurement. The explicit 2 GiB/512 MiB profile
bounds the paired working dataset; it does not raise a global default. Record the built native options, observed runtime
memtable bytes/stalls/snapshots, and batch progress alongside the workload
results. A native fixture-capacity failure is distinct from SQL query-memory
admission and must not be hidden by switching an ephemeral fixture to local
storage or reporting a compilation/configuration-only run as measured evidence.
See the [v0.5.0 qualification record](v0.5-release-qualification.md) and the
[selected profile correction](https://github.com/cntryl/cassie/issues/1113#issuecomment-6879208650)
and [operator scope amendment](https://github.com/cntryl/cassie/issues/1113#issuecomment-6879529857).

### Paired storage-mode advantage harness (#1360)

`BENCH_TIER3_STORAGE_MODES_MODE=paired` runs a second mode of the same bench
binary. The default `qualification` mode and its ten cases are unchanged. Paired
mode seeds one database and times both arms in the same process with the
same query budget, result-cache setting (off) and worker count. The default
loads every original table in memory in its original order. Each timed sample
includes result materialization and the fingerprint check. Heap and column
samples alternate (ABAB) and the report ratio is `heap_seconds / column_seconds`,
so above 1 means the column arm is faster.

| Variable | Default | Meaning |
|---|---|---|
| `BENCH_TIER3_STORAGE_MODES_PROFILE` | `100k_256m` | `100k_256m` (256 MiB query budget, historical result checks), `100k_2g` (historical 2 GiB budget) `1m` (1,000,000 rows, 4 GiB query budget, 8 GiB/1 GiB memory mode), or `1m_local` (same rows and query budget in a fresh native local database) |
| `BENCH_TIER3_STORAGE_MODES_FIXTURE` | `all` | `narrow` seeds the narrow fact and dimension pairs; `wide` seeds only the wide pair and runs only wide-fact queries. `all` preserves the original combined fixture. |
| `BENCH_TIER3_STORAGE_MODES_ROWS` / `_WIDE_ROWS` | profile / 100k | Override fact rows and the wide pair's rows (eight narrow columns plus a 1 KiB unselected `payload TEXT`). Combined `all` mode still caps wide rows at narrow rows. |
| `BENCH_TIER3_STORAGE_MODES_MEASUREMENT` | `0` | `1` enforces at least 5 warmup and 30 measured rounds and turns the heap-versus-heap control on; normal runs default to 1 and 5 |
| `BENCH_TIER3_STORAGE_MODES_WARMUP` / `_SAMPLES` | 1 / 5 | Override rounds (raised to 5 / 30 in measurement mode) |
| `BENCH_TIER3_STORAGE_MODES_CONTROL` | measurement | Time a second heap sample of each primary query to measure the noise band |
| `BENCH_TIER3_STORAGE_MODES_BOOTSTRAP` | `2000` | Bootstrap resamples for the 95% confidence interval of the median paired ratio |
| `BENCH_TIER3_STORAGE_MODES_STRICT` | `0` | `1` requires the complete qualified advantage pass for a zero exit; diagnostic runs still report measurements |
| `BENCH_TIER3_STORAGE_MODES_REQUIRE_VECTOR` | `0` | `1` asserts `column_vector=eligible`, `column_vector_batches_delta > 0`, `row_documents_delta == 0` and `fallback_reason=none` on the column arm; `column_vector`/`column_vector_reason` come from EXPLAIN and the two deltas from the arm's counted run (`column_vector_reads`, `row_documents_built`); a missing token fails instead of being assumed |
| `BENCH_TIER3_STORAGE_MODES_QUERIES` | all | Comma-separated name substrings to run (`amplification` and `footprint` select those probes) |
| `BENCH_TIER3_STORAGE_MODES_FOOTPRINT` / `_FOOTPRINT_ROWS` / `_AMPLIFICATION_ROWS` | on / 100k / 20k | Local-mode disk footprint sub-run and write-amplification fixture size |
| `BENCH_TIER3_STORAGE_MODES_OUT` | `target/storage_modes_paired.json` | JSON report: raw samples, p50/p95, bootstrap CI, evidence, gate result |

The `1m_local` profile uses the released local constructor's native defaults.
Its report records actual native total, memtable, flush and transaction-pool
bytes. It uses 250-row COPY batches for fact loading and amplification. Treat
local and memory profiles as separate measurements. The declared query budget
and expected result fingerprints apply in both profiles. Set
`BENCH_TIER3_STORAGE_MODES_FIXTURE=narrow` to isolate the primary fixture for the
1m comparison and `BENCH_TIER3_STORAGE_MODES_FIXTURE=wide` at 100k to isolate the
wide pair from prior narrow loading.

An incomplete COPY stops setup, records the failed table and row range, and
exits unsuccessfully. A selected query that cannot produce all samples is also
a failed run. A wide-only run records `advantage_status=not_run`, and selecting
only one primary query records `partial`. Only the 100k/256 MiB memory profile
with measurement mode, a heap-versus-heap control, both independent oracles,
and observed column-vector scans without fallback can report an advantage pass.
Other profiles and smoke runs record diagnostic comparisons. The report writes
completed query results before each optional amplification or footprint probe
and records which probe is still incomplete until it returns.

Primary queries are the narrow projection and the filtered aggregate. The gate
passes when the lower bound of the 95% bootstrap interval of the median paired
ratio exceeds `1 + noise band`, where the band is the largest excursion from 1 of
the heap-versus-heap control interval; a median of at least 1.25 is the reported
target. Reported-only queries are the full scan, an aligned 1% selective range
(for pruning), the four join orientations, the three wide-fact queries,
COPY/UPDATE write amplification and local-mode disk footprint (a separate
sub-run per arm, because it concerns on-disk layout). Cassie exposes no Midge
write-byte counter, so amplification reports the `storage.data.writes` operation count (observed as 0 in the smoke run, so not yet a usable signal) and a
memtable-byte-delta proxy per logical row. Before timing the harness asserts
result equality between arms, the independent oracle, and EXPLAIN
`storage_mode`, and records selected-field reads, ownership-validation reads,
logical reads, `column_batches` counter deltas and the process peak query memory.

Quiet-machine procedure for a recordable run:

1. Pause other agent lanes, builds and indexers; use AC power; run under
   `caffeinate -i`; start only when the load average is below 1 (`uptime`).
2. Record `pmset -g therm` before and after the run; a thermal or CPU-limit
   warning invalidates it.
3. Build once: `cargo bench --locked --bench tier3_system_storage_modes --no-run`
   (release profile), then run that single binary:
   `caffeinate -i env BENCH_TIER3_STORAGE_MODES_MODE=paired BENCH_TIER3_STORAGE_MODES_MEASUREMENT=1 BENCH_TIER3_STORAGE_MODES_PROFILE=100k_256m cargo bench --locked --bench tier3_system_storage_modes`
   and repeat with `BENCH_TIER3_STORAGE_MODES_PROFILE=1m` for the larger scale.
4. Record host model, OS (`sw_vers`), `rustc -Vv`, the `cntryl-midge` version
   from `Cargo.lock` and, for a path or git dependency, its commit, plus the
   Cassie commit and the JSON report.

A run taken without these conditions is labeled not-quiet and is evidence that
the harness works, not an advantage measurement.

When a scenario changes owners without changing behavior, it keeps its existing scenario ID. When a Tier 3 representative case is intentionally repeated as part of a Tier 5 curve, the scale case uses a distinct `perf.scale.*` ID.

### Tier 3 query accounting

In `tier3_system_query`, the exact vector, HNSW, IVFFlat and vectorized join
closures each execute one query. The join must return 50 distinct in-range
`user-N` names, each paired with the fixture total `N % 100`. The SQL has
no ordering requirement. The column aggregate executes 32 queries per
closure and records one result row per query.

These Tier 3 scenarios retain their IDs, SQL, fixtures and query units.
Discard earlier rates and normalized counters for the four single-query
cases. The old accounting reported 2, 4, 4 and 4 operations respectively.
Discard earlier column cardinality values of 32 as well. Capture fresh
baselines before using `--baseline` or `STRESS_BASELINE` for these cases.

## Typed Runners and Timing

Every benchmark declares a typed `BenchmarkTier`; generic tier constructors are not part of the contract.

| Declared tier | Allowed runner | Timing model |
| --- | --- | --- |
| `BenchmarkTier::Tier1` | `measure_micro` or `measure_micro_batch` | Production-kernel micro measurement, optionally repeated in a bounded batch with explicit normalized operation counts |
| `BenchmarkTier::Tier2` | `measure`, `measure_counted`, or `measure_counted_batch` | One subsystem operation, optionally repeated in a bounded batch with explicit normalized operation counts |
| `BenchmarkTier::Tier3` | `measure_batch` | Fixed-duration embedded batches |
| `BenchmarkTier::Tier4` | `measure_batch`; `record_external` only for genuinely external harnesses | Fixed-duration boundary work |
| `BenchmarkTier::Tier5` | `measure_batch` | Fixed-duration scale or saturation batches |
| `BenchmarkTier::Tier6` | `measure_batch`; `record_external` only for genuinely external harnesses | Fixed-duration endurance batches |

The scenario registry declares the tier, operation unit, evidence role, and fixture class for every scenario. Before any measurement, the harness rejects a mismatch between the declared tier and owner prefix, runner or timing mode, fixture class, or fixture size.

External timing records the elapsed interval once. `record_external` receives the completed-operation count and elapsed duration for the whole interval; it never multiplies elapsed time by completed operations.

Simple query, extended query, portal fetch, cancellation, multi-statement, and binary extended-query integration rows use bounded fixed-work batches. Simple query, extended query, portal, multi-statement, and binary extended-query use 64 transport invocations; cancellation uses eight because every operation waits for the bounded cancellation handshake. Portal and multi-statement calls each retain their two declared logical fetch or query operations, while the remaining calls retain one logical operation. This produces stable gate-quality samples without misclassifying deterministic operation counts as duration caps.

The Tier 1 FSST encoding kernel batches four complete 1,024-value encodes and normalizes the elapsed time back to one encode operation. The codec work and fixture are unchanged; the batch raises each measured interval above host-scheduling jitter while retaining per-operation evidence.

The two 128-item binder and planning owners batch 256 fixture invocations per measured sample and
record `fixture_invocations_per_sample=256`; parameter binding batches 8,192 fixture invocations
because its kernel is materially shorter. The elapsed interval covers the full batch, while the
completed count remains normalized to statements, parameters, or plans. This raises sub-millisecond
rows above timer noise without changing scenario IDs, fixture identity, or logical operation units.
The qualified-operator parser owner records one statement containing 8, 16, 32, 64, or 128 qualified binary
operators and batches 64 parses per sample. The operator count is a fixture parameter; each
completed operation remains one parsed statement.
The 2,048-candidate posting-merge owner batches 512 complete production merges per measured sample
and retains `candidate` normalization, lifting the fixed-operation window above scheduler noise.
The 2,048-candidate hybrid-fusion owner applies the same 256-invocation bounded window and records
the exact aggregate result-cardinality and candidate counts, while retaining `candidate` as its
logical operation unit.

Correctness, evidence, setup, and configured resource-bound failures are hard gates and panic. The default and smoke profiles report timing-noise diagnostics without making them fatal when correctness and evidence are intact. The release profile additionally requires every intended optimization gate to retain gate-quality trust, so unstable variance, sub-resolution timing, or an invalid measurement shape fails that owner instead of producing canonical evidence.

`document_create_get/10k` is retained as diagnostic mutation evidence rather than an intended release regression gate. Creating documents against the fully indexed 10k fixture triggers non-stationary index maintenance, so shared-runner timing variance is evidence about the mutation environment, not a stable transport regression signal. The Tier 4 HTTP query and vector-search rows remain the trustworthy release gates and run first against the pristine shared fixture; each HTTP query sample executes a fixed batch of 128 requests, preserving one request as the logical operation while lifting the measured sample above transport scheduling noise. Tier 4 HTTP, pgwire simple-query, and protocol-comparison owners use the same score-index seek and return 20 rows, keeping the HTTP transport measurement within the REST request deadline on the 10k fixture. Tier 4 pgwire multi-statement samples use two indexed 10-row component queries. Tier 4 pgwire simple-query samples likewise execute fixed batches of 64 complete queries, avoiding a duration-loop shape whose intentionally serial throughput can be mistaken for capped capacity. The document row runs last so its state changes cannot contaminate either stable gate, while still enforcing request completion, response correctness, runtime evidence, and artifact retention. Tier 4 and Tier 5 time exactly the named create and get requests, while the Tier 6 soak uses an explicit create/get/delete cycle to keep its hour-long fixture bounded.

The manual **Bench Integration** full profile adds a same-build admission
diagnostic to the existing `tier4_integration_pgwire` mixed fixture. It keeps
the ordinary three-arm receipt and records three separate observer-off/on
pairs on the same warmed connections in alternating order. Every arm checks
16 replies for each of the six point-read and two aggregate-read clients.
Observed arms match a server sample to each checked reply by backend PID
and one-based request ordinal. They verify that no statement remains queued
and no SQL or operator worker still holds capacity at arm boundaries.

The separate `tier4-integration-pgwire-mixed-admission-observed-aa.json`
artifact reports client wall time, admission wait and re-waits, inclusive
engine worker time, and separate acquisition counts and time for the
feedback lookup, mutation, and pending locks encountered on that worker.
Those lock timings are part of the worker interval. Zero acquisitions
record a phase the worker did not enter. The observer-off/on pairs measure
the observer's cost under the ordinary wake policy. They establish the
measurement baseline for [#1874](https://github.com/cntryl/cassie/issues/1874).

## Fixtures, Setup, Cache, and SQL

Filtering happens before setup. Fixture construction is lazy, one fixture is reused per owner and scale, and fixture construction plus preflight remain outside measured closures. Preflight may validate fixture counts and plans, but it must not execute or warm the timed statement. Artifacts record setup time separately from measurement time.

Runtime evidence records an explicit `storage_read_unit`. Bucket-native time-series queries report logical `time_series_bucket` reads from the access-path counter. Other embedded paths report `runtime_storage_read`; storage reads, candidate counts, peak query memory, result-cache hits, and fallback counts are per-sample scalar observations because cache and duration-batch completion can legitimately vary. The complete-manifest validator uses each observation's worst-case maximum and continues to accept legacy invariant metadata. Setup must not warm a timed query to hide cold-versus-cached behavior.

Duration-based batches record their actual completed logical-operation count and normalize cumulative storage-read, candidate, result-cache, and fallback counters to one operation. Each Tier 3 time-series representative executes two unchanged partition-and-time-bounded queries per measured closure, declares `query` as its logical unit, and reports the exact 512-row cardinality of one query rather than the summed batch cardinality. The registered 15-minute, 1-hour, and 1-day owners use independent copies of the same deterministic 100k source fixture and create the selected bucket index outside the measurement boundary, preventing cross-width derived-state contamination. This batching changes only measurement shape; its fixture, setup boundary, path and fallback proofs, sampling, thresholds, and trust policy remain unchanged.

Full-index representative and scale fixtures load source documents in bounded batches of at most 5,000 rows before creating full-text and scalar indexes. This produces the final full-text artifact once after source loading instead of repeatedly rebuilding the growing whole-index state inside each untimed document batch. The paired live-index profile (`tier5_full_text_live_ingest_*`) instead creates the full-text index first and ingests documents through the maintained path, reporting write throughput, p95 query latency, index bytes per update, forced-rebuild time and the stale-index fallback window next to the bulk-build baseline.

Initial vector-index publication and vector-index removal page normalized vectors, HNSW nodes, and
IVFFlat memberships through data transactions of at most 5,000 sidecars. The vector manifest is
published after initial batches and removed after cleanup batches, so a failed attempt remains
retryable without exposing partial indexed state. A full HNSW build interns nodes to dense indexes and compares stored vectors without per-distance allocation, so its cost is dominated by distance computations: 10k 32-dimension vectors (m 16, ef_construction 64) build in under 1 s, and the paired `vector_index_churn` profile exercises 2k and 10k rows.
Sourced-vector backfill uses the [recoverable publication contract](vector-index-publication.md):
staged payload and sidecar transactions are bounded separately, while validated base-row updates
and their applied marker share one atomic data transaction. This does not establish a bounded
memory or large-scale backfill performance guarantee.
Prepared scalar-index publication and cleanup use transactions of at most 5,000 entries and flush
the owning database family after every eight committed batches and after the final partial interval.
This bounds encoded index-key memtable accumulation without forcing an L0 flush after every
transaction, while publication metadata remains hidden until every bounded index batch is durable.

Tier 3 join and time-series domain fixtures use the same 5,000-row transaction ceiling. Time-series batches incrementally maintain the pre-created bucket index. The Tier 5 lifecycle fixture uses the same ceiling while seeding its rollup and retention source rows. Rollup and retention structures belong to that lifecycle fixture and are not prepared by the Tier 3 window-scan owner. The representative 100k scale, query semantics, and Midge response timeout remain unchanged.

Fixture classes are part of scenario ownership: Tier 2 is capped at 2,048 rows; Tier 3 uses one representative 100k case per access-path family; Tier 4 normally reuses 10k rows; Tier 5 owns the 10k/100k/250k curves; and Tier 6 uses the two declared 100k and 10k fixtures. A join fixture must be visible to the actual integration harness before its timed query is eligible to run.
The Tier 5 join curve builds its scalar probe index outside the measurement boundary and requires
observed index seeks as well as vectorized execution, keeping the limited query bounded at every
declared scale without widening its hard analytical deadline.

Every network benchmark listener uses a non-empty credential backed by a Cassie role. Passwordless bootstrap is embedded-only and cannot be used to make a listener benchmark pass.

Execution-result caching is disabled for every benchmark owner except the dedicated Tier 2 result-cache benchmark. Every result records the observed cache-hit count so cache isolation is evidence, not a scenario label.

Dynamic SQL values always use bound parameters in benchmarks and their fixtures. SQL formatting is limited to identifiers chosen by a closed, validated helper. Parameterization tests prove that boundary without adding hostile-input examples to benchmark fixtures.

Successful 100k analytical cases use and record the explicit 64 MiB benchmark-only query-memory profile. The legacy graph representative and its 128 MiB profile were removed in v0.6.0 with the legacy graph feature. The mapped-graph representatives described under [Graph benchmarks](#graph-benchmarks) use the same 64 MiB profile; no dedicated larger graph profile exists. This replaces proportional column-batch memory overrides and does not change the 10 MiB runtime default.
The Tier 5 250k analytical curve records a separate 100 MiB benchmark-only profile; it remains a
hard bound and uses a 120-second per-query timeout so the curve measures completion rather than the
30-second runtime default. Neither setting widens runtime defaults or the 100k representative
contract.
The preserved dense-join row records `benchmark_resource_profile=dense_stream_selection_64k` and uses a benchmark-only 64 KiB query-memory budget with a join batch size of 64. This paired profile admits controlled source rows and retained output while preserving `dense_stream_preemptive_temp_budget` selection: the batch estimate is also 64 KiB. Its 100k fixture, SQL, two-row result and runtime read/cleanup evidence remain unchanged; the 64 MiB profile continues to apply to column-analytical cases, and runtime defaults are unchanged.

The isolated `perf.core_read.recursive_cte.100k` row uses
`benchmark_resource_profile=recursive_cte_materialized_fanout_2g`, a finite
2 GiB query-memory budget and no query deadline. Its unchanged depth-six SQL
joins each recursive delta with ten fanout rows before filtering. The final
100,000-row delta therefore materializes 1,000,000 joined rows that the filter
rejects. Qualification requires 111,111 final rows, six nested-loop joins,
1,111,110 total joined rows, an accounted peak within 2 GiB, and complete query
memory and worker cleanup. Only recursive fixtures above 100,000 expected result
rows use this profile; smaller recursive fixtures retain 64 MiB. This profile
describes the current materializing execution path and does not qualify future
typed or streaming execution. A filtered development-profile smoke run supplies
diagnostic evidence; production performance still requires the complete native
benchmark acceptance gates.

The adaptive column acceptance gates are:

- no selected codec exceeds the complete plain encoded size;
- unrequested chunks receive zero reads and decodes;
- incompressible fixtures have no more than 5% p95 regression from the plain path;
- the representative wide-text compression workload retains its selected codec only when
  end-to-end p95 improves by at least 15%;
- representative ALP chunks reduce complete plain bytes by at least 75% while the paired
  selective query remains within 5% p95 of forced plain;
- selected compressible fixtures reduce derived-format bytes by at least 25%;
- selective results, fallback, freshness, cancellation, and memory limits remain exact
  under corruption and publication failures.

Tier 2 owns paired, same-fixture acceptance rows for those latency gates:
`perf.column.selective_encoded_scan.2k` is compared with its forced-plain baseline at a
maximum p95 ratio of `0.85` and batches 256 exact queries per measured sample, while
`perf.column.incompressible_adaptive_scan.2k` is compared with its forced-plain baseline at a
maximum ratio of `1.05` and batches 8,192 exact queries. The benchmark validates codec choices
before timing. Forced-plain
rebuild is benchmark-only and is not a SQL or runtime configuration surface.

The ALP-specific pair uses the same distributed 2k float fixture and batches 8,192 exact queries per
measured sample. `perf.column.alp_selective_scan.2k` is compared with its forced-plain baseline at a maximum p95 ratio of `1.05`; every candidate chunk must also use no more than 25% of its plain decoded bytes. Exact scale predicates are evaluated over checked scaled integers and only selected floats are reconstructed. Non-exact literals use the general semantic comparison path.

The FSST-specific pair uses a 2k high-repetition UTF-8 fixture, places one matching row in each
256-row segment, and batches 512 exact queries per measured sample. Every candidate chunk must
select FSST and use no more than 75% of its plain decoded bytes. `perf.column.fsst_selective_scan.2k` is compared with its forced-plain baseline at a maximum p95 ratio of `1.05`. Candidate and baseline execute in alternating order within the same sampling invocation so host drift cannot manufacture an advantage. The predicate scans every segment while selected projection validates every encoded value and materializes only the eight matching strings.

All four Tier 2 column pairs compile their physical plans before measurement and time only
session-aware physical execution over the active Midge deployment profile. Parser, binder,
planner, cache orchestration, and durable operator-feedback persistence are excluded from this
subsystem signal. Each candidate/baseline pair owns an independent runner group and alternates
one-query `ABBA` and `BAAB` blocks within and across samples; exact row counts and column-path
counters remain correctness gates.

Each result records, from observed execution rather than expectation alone:

- environment and configuration labels;
- result cardinality;
- selected access path and fallback reason, with an explicit preflight, operation, or runtime-metrics evidence source rather than a registry declaration;
- storage reads and point fetches;
- candidate counts;
- peak accounted query memory;
- configured worker count and leaked active workers as distinct values; gate rows require the latter to be observed as zero after the sample;
- execution-result-cache hit count;
- setup time and measurement time.

Candidate and fallback metrics are scoped to the scenario's access family. A fallback in an unrelated search, vector, join, analytical, or lifecycle subsystem cannot contaminate another scenario's evidence row. SQL query, system, scaling, and mixed-load gate rows must attach untimed plan preflight evidence before measurement.

Tier 3 column and vector representatives additionally assert exact fixture results, deterministic ordering, final-path read and candidate bounds, peak accounted memory, and zero live reservations or workers after measurement. Tier 4 portal evidence asserts two ordered, disjoint pages under cumulative limits. The cancellation diagnostic synchronizes a real CancelRequest with an active query at `pg_sleep` entry and requires a silent cancellation connection, SQLSTATE `57014`, bounded reads, and query cleanup. Smoke runs exercise these checks diagnostically.

## Tier 5 Scale and Saturation

Tier 5 has explicit query, retrieval, lifecycle, and transport owners. Its required curves cover:

- dataset sizes of 10k, 100k, and 250k rows for applicable query, retrieval, replay, rebuild, and lifecycle cases;
- column encoded-query and one-row DML write-amplification curves at 10k, 100k, and 250k rows;
- client counts of 1, 2, 4, 8, and 16 for applicable transport and concurrency cases;
- worker counts of 1, 2, and 4 for applicable execution cases.

Every applicable owner emits evidence for every value on its declared axis. These are manual, environment-labelled scale curves, not production capacity claims.

The `tier5_connection_storm` diagnostic owner holds four authenticated pgwire sessions at a
four-session plaintext loopback limit with 32 handshake slots and 16 overflow slots, uses SSL negotiation replies to establish that eight overflow sockets are held
open, and queries on an established client while those sockets remain occupied. It also launches
24 additional connection attempts, but does not establish their precise overlap with the query.
It records explicit `53300` rejections, EOF/reset closes, query latency, sample duration,
runtime metrics during and after the burst, and one process RSS/cumulative CPU sample when `ps` is
available. That process includes both server and clients and the sample is not a peak measurement.
It sends a cancellation through the overflow lane after an established client's query enters
`pg_sleep` while the normal slots remain occupied. It verifies silent closure of the cancellation
connection and `57014` from the active query, then releases a session and checks that a replacement
can connect and query, recording recovery time and attempt count. Results describe the local
fixture and are not deployment capacity qualification.

The projection lifecycle owner measures replay and refresh/rebuild at 10k, 100k, and 250k source
rows. Its rebuild fixture projects the numeric `score` column so the 250k source-row curve remains
within the documented 100 MiB query-memory ceiling. Full verification and row-hash repair use the
representative 100k fixture. Repair setup
marks one output row hash stale and persists the failed verification report before timing; the
measured operation contains only `REPAIR PROJECTION ... SCOPE row`, its mandatory post-repair full
verification, and audit publication. Exact completed/verified state, runtime resource bounds, and
the common evidence counters remain hard gates.

## Tier 6 Duration and Resource Gates

`CASSIE_BENCH_SOAK_DURATION_SECONDS` sets the measured duration for each Tier 6 scenario and defaults to `3600`. The `--soak-duration-seconds` command-line option takes precedence over the environment variable, which takes precedence over the default.

The canonical local evidence run declares
`CASSIE_BENCH_DEPLOYMENT_PROFILE_ID=workstation-apple-m5-arm64-apfs`. The runner
rejects unknown profile IDs and records the selected profile in every artifact. This arm64/APFS
profile is valid Cassie evidence, but it does not replace representative native-Linux evidence.
The profile definitions, artifact identity, retention, and ownership contract are maintained in
[Deployment Profiles](deployment-profiles.md).

Tier 6 disables warmup and cooldown. It divides the resolved total duration across its measured samples and records both the total and per-sample duration. Smoke validation may explicitly lower the duration through the command-line option or environment variable; that result remains diagnostic rather than endurance evidence.

Durations below 3,600 seconds are rejected outside the smoke profile. The complete-suite validator also requires every Tier 6 owner to declare at least 3,600 configured seconds and every Tier 6 summary to contain at least one hour of observed measured wall time, so shortened artifacts cannot satisfy endurance acceptance.

A complete default Tier 6 suite measures at least one hour per scenario. The
indexed recovery soak runs two pgwire writers and one reader against a growing
local table and flushes its data family while traffic runs. It checks that
EXPLAIN selects the marker index before and after reopening. After a graceful
shutdown and reopen, it reconciles the exact sequence range and count for each
writer and probes early, middle, and late markers through the index. The
fixture setup and recovery verification sit outside the measured window.

Transport-soak throughput is retained as diagnostic evidence because its sustained create/get/delete lifecycle intentionally changes the disk-backed store throughout the run. Completed-operation variance across equal wall-clock windows therefore describes non-stationary transport churn rather than a stable optimization baseline. Its result, resource, cleanup, and duration requirements remain hard gates, and the artifact retains every sample so degradation remains visible.

A release-profile owner containing only explicitly diagnostic rows may accept the stress harness's
`QualityFailed` result solely when no comparison baseline is present and every retained summary has
diagnostic trust. Cassie's adapter still rejects empty or mixed-trust runs and every correctness,
budget, regression, strict-diagnostic, and artifact failure. This exception lets the transport soak
retain honest non-stationary throughput evidence without weakening its endurance invariants.

## Complete Artifact Manifest

A complete-suite artifact contains one run ID, commit, toolchain, sample profile, and unfiltered result set for the full declared timed owner registry. The validator rejects missing or extra owners, mixed run metadata, stale results, filtered artifacts, and fixture or evidence mismatches. The registry preflight compares the timed owners and tiers against this manifest. The [mixed time-series qualification](time-series-mixed-workload-qualification.md) uses its own campaign and evidence.

The default Tier 1-4 manifest also sums owner wall time and panics when that total exceeds 900 seconds. Owner wall time includes setup and measurement, while the artifact retains their separate durations for diagnosis.

Filtered and smoke runs are diagnostic artifacts and never overwrite a complete owner suite's `latest.json`. Local fallback artifacts and percentiles are comparative developer evidence only. Production latency, capacity, and disk-backed claims require retained evidence from a named deployment profile.

## Acceptance Commands

Run an owner locally with `cargo bench --locked --workspace --bench <target>`;
set `STRESS_PROFILE=smoke` for a diagnostic smoke case and `STRESS_OUTPUT_DIR`
to retain raw `cntryl-stress` artifacts. See [Benchmark navigation](benchmarks.md) for local and hosted
run instructions.

GitHub Actions runs the suite on native Linux arm64. Bench Smoke runs only when
it is started manually. It compiles all workspace bench targets and runs the
registered timed and product smoke owners. The shared `bench-run.yml`
runner gives every timed owner its own job: Bench Tiers 1–3 runs registry tiers
1–3 daily, Bench Integration runs tier 4 and Bench Endurance runs tier 5 weekly,
and Bench Soak runs each tier 6 soak monthly with a six-hour job limit and at
least 3,600 measured seconds in full mode. The separate Bench Product workflow runs non-vector metrics serially and permits one
selected vector configuration and query range per dispatch. Full hosted vector
runs need the configured private HTTPS corpus input; verify the recorded input
hashes before treating a run as product evidence. Smoke runs and incomplete
vector shards remain diagnostic. Uploads contain raw benchmark results, never
the private corpus.

## Benchmark Scope Boundary

Benchmark source and test files remain under 1,000 lines. Cassie's suite does not add coverage for Midge durability, WAL, snapshot, or recovery mechanics; those remain Midge responsibilities. Benchmark completion does not by itself close deployment-profile or disk-backed production evidence.

## Typed Execution and Physical Storage Boundary

The [finite query-engine target](query-engine-target.md) separates Midge column
families (database namespaces), ColumnStore field-key tables,
CBM1 derived acceleration, and the Planned common typed-column relational
pipeline. Existing typed buffers and selected encoded kernels in this document
describe specialized acceleration; they do not claim that every relational
operator currently carries one common column-batch representation.

The [finite type contract](type-contract.md) and private batch/type/kernel laws
precede adoption under [#752](https://github.com/cntryl/cassie/issues/752)/[#753](https://github.com/cntryl/cassie/issues/753), followed by
dependency-ordered scan/filter/projection, aggregate/join and order/set/window
work. Current codec tags, latest-only layouts, generation fences, authoritative
fallback, query-accounting scope and measured benchmark objectives remain
unchanged. No disk-spill implementation, public batch ABI, durable encoding or
native capacity/SLO is introduced by this foundation.

### Graph topology-axis scaling fixtures

The selected Tier 5 graph curves vary a topology parameter rather than the
standard dataset row count. The narrow exception applies only to these exact
`tier5_scaling_graph` workload/scale/actual-mapped-row tuples, with Tier 5,
`Batch` timing and the `Scaling` fixture class:

| Workload | Scale | Actual mapped rows |
| --- | --- | --- |
| `graph_degree_scaling_query` | `degree-16` | 33 |
| `graph_degree_scaling_query` | `degree-64` | 129 |
| `graph_degree_scaling_query` | `degree-256` | 513 |
| `graph_depth_scaling_query` | `depth-2` | 5 |
| `graph_depth_scaling_query` | `depth-4` | 9 |
| `graph_depth_scaling_query` | `depth-8` | 17 |
| `graph_fanout_scaling_query` | `fanout-2` | 29 |
| `graph_fanout_scaling_query` | `fanout-4` | 169 |
| `graph_fanout_scaling_query` | `fanout-8` | 1,169 |

Scale IDs include their topology axis because the runtime fixture tracker
requires one fixture identity per benchmark owner and scale. A depth-two chain
and a fanout-two tree are distinct fixtures, so they must not share scale `2`.
The bare numeric graph scales are rejected. This keeps the global identity
guard unchanged; the source-backed Jev decision selected axis-qualified scales
(probability 0.97), rather than widening or exempting that guard. Scenario IDs
and the measured topology points are unchanged.

Mapped rows count vertices plus edges. Degree uses one hop, depth uses fanout
one, and fanout uses three hops. Each rooted tree is measured under the same
64 MiB query budget. These small topology fixtures complement the Tier 3 100k
representatives; they make no representative-throughput claim. All other Tier 5
fixtures retain the existing 10k/100k/250k row-count requirement. Other owners,
workloads, scale strings, row counts or fixture classes cannot use this
exception. Source-backed Jev selected the exact topology-axis exception over
expanding the generic allowed row sizes (probability 1.00).

Scaling preflight uses plain `EXPLAIN` to validate the indexed access path.
It must not execute or warm the timed query. Measured executions supply graph
read counters through `runtime_evidence`; `EXPLAIN ANALYZE` remains appropriate
for separate correctness/diagnostic evidence, not this timing preflight.

The registered `local-dev-graph-topology-memory-64m` deployment profile names
these topology-axis fixtures explicitly, uses in-memory Midge, and records the
fixed 64 MiB query budget. Its fixture scale is `graph-topology-axes`, not a
synthetic 10k/100k row label. Default scenario-to-profile selection uses this
profile only for a valid Tier 5/Batch/Scaling scenario matching one of the nine
exact owner/workload/scale/mapped-row tuples above; existing generic profile
selection stays unchanged. The launcher assigns the topology deployment
profile to this owner and retains the campaign run identity and actual host
metadata. The graph runner and complete-suite validator require this value
when an explicit deployment profile is present. Direct Cargo runs can still
use the implicit topology profile. The assembler must summarize all nine
emitted scenario artifacts as well as running them before claiming the artifact
contract passed.

For a local diagnostic run, pass its complete graph-owner JSON artifact to:

```sh
cargo run --locked --example summarize_graph_scaling -- <graph-artifact.json>
```

This helper requires nine scenario summaries and the explicit topology profile
metadata, then calls the shared summarizer for every registered topology point.
Its storage field is the registered profile's declared storage label; physical
memory mode is established by the benchmark's explicit constructor, not by that
label. This diagnostic helper does not relax the separate release-artifact
validator or promote local samples to release evidence.

The repaired nine-point topology smoke and the shared all-nine artifact
summary passed on `051af760`; exact raw samples, profile metadata and outcome
are retained in [graph qualification](graph-v060-qualification.md). One sample
per topology point is diagnostic correctness evidence, not a scaling curve.
