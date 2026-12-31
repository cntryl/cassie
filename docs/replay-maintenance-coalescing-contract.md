# Replay maintenance coalescing: proof gate

## Selected local SQL acknowledgement path (#1630)

For server-owned local storage, an ordinary SQL row write with a confirmed native
buffered publication can acknowledge before projection hash retirement. An
eligible plain transaction publishes its rows,
transactional indexes, checkpoint, generation, and hash debt in one native WAL
commit. The primary publication invalidates the old root. Deferred work is
selected only after a known successful native commit and while the server owns the
repair task. Writes that require other derived-artifact work retain those obligations.
Staged or unknown outcomes, cloud writes, and embedded storage without a repair
owner retain their established paths.

The repair task consumes the existing durable hash debt in bounded pages, one
owner per server, with a bounded delay and nonblocking table admission. Foreground
writers only signal that debt may be present. Repeated writes can advance the same
marker. Repair checks the owning relation, generation, and exact debt before
publication and uses the existing bounded eager or stale hash path. Busy or
interrupted work remains pending for another pass. A known unknown outcome stops
repair under the existing quarantine. Startup recovery reads the same durable debt
and retains its existing repair path. No new persistent format or storage layer is
required.

While debt is pending, direct hash reads retain their incomplete-coverage behavior.
SQL projection views and export manifests must present pending coverage without
advertising a prior root as current. Row and checkpoint reads remain available.
The worker refreshes visible metadata only after a generation-fenced publication.
The foreground and background commits keep the published Midge 0.12.1 buffered
WAL policy on local storage. Cloud commits wait for the fsync of the local cache,
but not for the upload. Cassie adds no wait of its own. The
released native WAL writer can still serialize writes with already-running syncs.

The same-binary local pgwire experiment accepted all 150 measured indexed replay
events with one buffered commit and retained read checks and current-generation
debt. It reduced pooled event p50 from 1.212 ms to 0.946 ms and p95 from 7.791 ms
to 1.416 ms. This selects the debt-and-worker design for implementation, following
the user direction and Jev's preference for bounded repair. Server qualification
must confirm the actual one-commit path, observer coverage, recovery, and whether
running repair delays later writes. The implementation below this section describes
the previous inline path and its retained fallbacks.

## Superseding buffered storage policy (2026-12-02)

Cassie-owned Midge transactions request WAL-backed publication under the
[SQL transaction contract](sql-replayable-transaction-contract.md). Local and
memory writes use `Buffered` and cloud writes use `CloudAsync`. Ordinary SQL and
maintenance use this policy without a transaction declaration. Synchronous
durability requests are rejected. Compatibility admission and native lifecycle
and resource-pressure flushes have their own ordering requirements.

For SQL writes with a confirmed native `Buffered` commit, generation-checked
rollup cleanup drops its transaction when the debt key is absent. A present
debt still uses the fenced delete. The eager hash path can publish its root and
metadata together after checking relation identity, generation and observed
metadata. Maintenance debt remains available for repair when a publication
fails. [Projection replay contracts](projection-replay-contracts.md) describe
how hash reads handle outstanding debt.

A small SQL write takes two native commits for each table (#1630, 2026-12-27):

1. The rows, generation, epoch, checkpoint and hash debt. The same commit removes
   the hash root. It records column-batch debt unless the table has no column
   index and the transaction proves that no such debt is outstanding. An index
   that is built at the same time is published only for the generation that it was
   built from.
2. The obsolete, row and range hashes that changed, the root, the metadata and the
   retirement of the debt, with the identity checks above.

The second commit applies to native buffered writes of tables with at most 512
rows, when at most 1,000 hashes change and the root is absent. All others store
the hashes in batches after a separate removal of the root. If the second commit
fails, the rows are readable, the root is absent and the debt refuses hash reads
until it is repaired. An eligible ordinary write above 512 rows also targets
two commits, with the second publishing stale coverage and retiring the owned
hash debt. Staged and cloud writes use their existing publication paths.

When buffered SQL writes overlap, the primary transaction stores the sum of
unpublished row changes in the projection hash debt. The optional
`pending_row_delta` and `overlapping` fields keep older markers readable. A
missing or untrusted delta requires counting the visible row keys under the
collection gate. A later finisher that finds no debt leaves the published count
alone. This applies even when earlier writes cancel out or change only values.

The stale publication records the resulting count and consumes the delta in
one transaction. Existing overlapping markers can be removed there. For a
known acknowledged SQL write in native local buffered storage, an ordinary
marker can also be removed in that transaction when its collection, artifact
and generation match and a published row count plus the persisted delta
produces the stale count by checked addition. The transaction checks the
base count in the fenced metadata. It asserts the relation, generation, absent
root, exact metadata and exact debt, including replacement with the same bytes
after its snapshot. A later primary derives its count from the new stale
metadata and records its own delta against absent debt.

Other ordinary writes with recognized debt keep the zero-delta marker and the
separate fenced clear. Legacy or untrusted deltas retain the visible-key recount,
and unrecognized debt remains available for recovery. A conflict or an unknown
terminal outcome does not authorize another clear. The atomic primary row and
checkpoint commit, acknowledgement position and buffered WAL policy remain the
same. After a process restart the projector resumes from its recovered
checkpoint and replays retained source events.

Jev selected this owned stale-publication route for #1630 (0.84). Qualification
requires exact native commit and WAL-append counts, competing-writer guards,
reopen before and after terminal publication, and post-acknowledgement timing
under the existing projector workload.

Maintenance still runs in the write path. The deferred-work designs below
retain their ownership, conflict, snapshot and recovery proof obligations.
Recovery and latency qualification require evidence from the buffered path.

## Historical design and evidence

The following sections record the earlier replay-only policy, source and
experiments. Their synchronous commit and strict-promotion descriptions apply
to those revisions.

### Projection-write latency direction (2026-12-02)

Cassie's local read-model path should acknowledge a replayable projector
transaction after its row and checkpoint mutations are accepted together with
Midge's buffered WAL policy. Rebuildable maintenance must not force the writer
to wait for synchronous publication when correct reads and recovery can be
preserved through durable debt and an exact fallback. Ordinary SQL, declared
strict transactions, and transactions promoted by non-replayable effects keep
their existing strict policy. This is a target contract; existing post-commit
paths still perform synchronous writes until each is changed and qualified.

The primary transaction must preserve atomic rows, checkpoint, transactional
indexes, collection generations, and applicable maintenance debt. An admitted
buffered commit can be lost after a crash; recovery must use the recovered
Cassie checkpoint and replay retained source events. Do not replace buffered
WAL with `best_effort` or claim power-loss qualification from a process restart.
The exact final effective policy and known successful commit outcome, rather
than the requested setting alone, select any replayable-only path. A failed or
unknown outcome must retain its existing conflict and recovery fencing.

Deferred work needs a bounded owner, durable and generation-checked artifact
ownership, retry and restart behavior, and snapshot-consistent query fallbacks.
Column-batch readers already reject debt; other paths require proof before they
can defer work. In particular, direct row-hash reads, hash listings, manifest
export, projection freshness views, rollups, materialized projections, concurrent
index creation, and retained statement snapshots must not silently report stale
artifacts as current. A process-local queue alone is not recovery evidence, and
a generation alone cannot identify every same-generation debt replacement.
The worker and persistent ownership contract remain unselected pending that
proof; no background repair implementation or latency achievement is claimed.

#### Selected first increment: omit an absent rollup-debt deletion

Rollup refresh currently performs its existing work and then attempts a
generation-fenced debt deletion even when the rollup-debt key is absent. The
empty native transaction uses a synchronous policy and can act as an incidental
durability barrier for earlier buffered writes. The selected local replayable
increment leaves all refresh, index, column, hash, and other artifact work in
place. After an actual successful, final local buffered SQL transaction, its
rollup-debt cleanup may read the debt key in the existing short-lived,
generation-checked transaction. If that key is absent in the transaction's
snapshot, it drops the transaction without writing or committing. This makes
no inference about whether an index, rollup, or future maintenance is needed.
A debt inserted concurrently after the absence read survives because this
branch performs no mutation. A present debt retains the existing fenced delete
and synchronous commit. Unknown outcomes are not retried.

Removing the empty synchronous commit deliberately removes its incidental
barrier: an acknowledged buffered transaction can disappear after a crash,
consistent with the replayable policy. It can also remove a prefix barrier for
other earlier buffered commits in the same Midge engine; those commits retain
their own documented durability policies. The existing primary strict commit and
all strict/default, mixed-effect, cloud, staged-DDL, direct replay API,
standalone COPY, and present-debt paths retain their current behavior. COPY
inside an explicit transaction follows that transaction's actual final policy:
it is eligible when wholly replayable and follows the strict path when promoted.
This is a narrow
acknowledgement change, not a claim that the complete transaction has no other
synchronous work or meets the latency target.

Before qualification, synchronized regressions must establish absent versus
concurrently inserted debt, existing debt and a real rollup, relation/generation
replacement, actual final buffered versus strict/default/mixed policy, and
restart plus replay from the recovered checkpoint. Observe the relevant native
commit source, distinguish an absent unexecuted baseline from measured RED, and
retain the full ordered gate. Recheck final-head caller-thread commit attempts
and engine-wide WAL counters separately; a skipped native call is not itself a
measurement of filesystem syncs or p50 improvement.

#### Bounded same-transaction hash construction: investigation only

The published Midge 0.7 transaction scan merges the transaction's write intents
with its snapshot, so a bounded heap-row scan can in principle see both prior
rows and this transaction's staged puts and deletes. The existing 256-row hash
segments can all shift after an insertion or deletion; a candidate must calculate
every affected segment and root. A current root does not prove that external
raw writes maintained row hashes. The exposed row-hash timestamps also require
an explicit compatibility decision if unchanged row hashes are reused.

The source-backed Jev choice selected retaining the existing path while the
bounded authoritative-scan alternative is unproven (0.90 versus 0.10); hash
reuse received 0.00. Adversarial leads for phantom rows, lock inversion, failure
and unknown outcomes, atomic snapshot changes, true count and byte limits, and
observable timestamps each require focused evidence. Jev is not proof. A
candidate must guard the entire scan-to-commit interval against both adapter
range deletes and escaped native writable transactions without deadlocking with
repeatable-read commits, preserve the existing raw interop boundary, and fall
back before staging any partial derived publication when eligibility fails.
The proposed true 512-row cap would stop covering the growing data collection
after row 512; the checkpoint collection remains small, and the baseline's
metadata-based threshold may itself be stale. Missing or stale metadata cannot
establish an exact larger-table count. No
same-transaction hash publication is selected or implemented by this record.

#### Selected next increment: one eager root and metadata publication

For the private finishing path of a known-successful, explicitly replayable
local buffered SQL transaction only, the existing eager hash rebuild keeps its
row scan, canonical row and range writes, range layout, threshold and debt
recording. Its final newly built root and merged projection-hash metadata may
publish together in one synchronous transaction in the owning database family.
The same snapshot must establish the original relation identity and built
generation, and the write must assert the exact observed metadata so a
concurrent checkpoint, version, definition or other metadata update cannot be
overwritten. Existing definition compatibility checks and metadata-persistence
failure injection apply. A known conflict or failure leaves the primary write
committed and hash maintenance debt available for the existing repair path;
an unknown native outcome quarantines the instance and is never retried blindly.
No new debt deletion is combined with this transaction. Direct rebuild, strict,
default, promoted, cloud, staged, and direct replay paths retain their existing
publication order and barriers.

The storage helper is public only to cross the engine/storage crate boundary;
it does not itself authenticate SQL mode or the primary commit receipt. Its
caller must supply a relation identity from an exact, known-successful native
buffered SQL commit whose sealed effective policy is replayable. The engine
call site enforces this precondition. Existing public direct-rebuild and
maintenance entry points keep their original behavior.

This deliberately changes the replayable private path's observable intermediate
state. Today a root can be synchronously durable and visible with older metadata
before a later metadata failure; the combined transaction publishes both or
neither, and a failure may leave no current root while debt remains. A crash can
likewise preserve a different prefix before this synchronous transaction. The
atomic row/checkpoint transaction and its replayable WAL policy do not change.
The root API returns no root when one is missing or generation-mismatched, and
the debt remains eligible for retry. Range-list and metadata readers do not
generally consult that debt; startup may continue after a repair failure, so
each affected reader must be verified individually and metadata alone must not
be represented as proof of a current root. This change does not
solve the existing same-generation debt ownership problem and does not optimize
the stale-coverage branch of the growing data collection above the threshold.

Jev selected this narrowly scoped root-plus-metadata option at 0.92, conditional
on focused proof; existing behavior scored 0.07. Required synchronized tests
cover metadata changes between snapshot and commit, relation replacement and
generation change, metadata and row-batch failpoints, known failure and unknown
before/after native publication, repair and local process restart, snapshot
observations, strict/direct controls and actual native sync counts. Authored
tests are not execution evidence; the full source review and ordered gate
remain required.

#### Retire eager SQL hash debt in the publication transaction

[#1630](https://github.com/cntryl/cassie/issues/1630) extends terminal eager
hash publication for known-successful native buffered SQL commits in both
default and replayable mode. In the same owning-family transaction, publish
the root and projection metadata and retire the matching projection-hash
debt. The finish generation, built generation and persisted debt generation
must agree, and the debt must name the collection and hash artifact. Keep
the relation, generation and metadata assertions at publication. The Midge
value assertion uses the exact observed debt bytes and checks the key's
sequence at commit, including a replacement written with identical bytes.

The eager native path leaves missing, malformed or unmatched debt untouched.
A conflict returns without another cleanup or a rewrite of the replacement.
An unknown terminal commit follows the existing quarantine and recovery
boundary. Reopen can observe the old debt and repair it, or observe the
published manifest with that debt retired. The primary row and checkpoint
commit remains the acknowledgement authority. Direct, staged and stale
coverage paths retain their existing publication and cleanup.

#### Measured pgwire COPY-probe lead

The projector's simple BEGIN, SET LOCAL and COMMIT messages each reach the
`pgwire_copy_parse` blocking worker, even though the COPY parser rejects their
leading keyword. A fixed-size ASCII check can identify a subset of those
non-COPY inputs without scanning unbounded SQL on the connection task. This is
an attribution lead, not an implemented optimization or a claim that COPY
parsing is the dominant end-to-end cost.
The preliminary local and memory per-exchange worker observations used source
`dcecc555b0d12693caed121f71c6c3337eaed5ad`, the
`replay-benchmark-observation` feature, three warmups and ten samples under
contention. Their global counters may include other work and are not latency
acceptance evidence. Local receipts were retained under the integration
worktree's ignored `target/assembly-line/projection-write/preliminary-worker-{local,memory}.json`.

The worker also runs the deferred schema-cleanup sweep before simple-query
preflight. At the time of this measurement, cleanup markers were durable and
`pending_schema_cleanups()` read storage without a cheap absence check.
A pending index cleanup can prevent index-name reuse, so omitting or moving the
sweep for arbitrary SQL can change the next statement's outcome. The worker
also owns the existing debug-injected retryable failure boundary. Any future
bypass must preserve COPY/error routing, cleanup timing or an explicitly selected
replacement contract, worker ownership and cancellation, and error precedence;
it needs synchronized real-wire and pending-cleanup coverage. Existing
`docs/pgwire-blocking-cleanup.md` remains authoritative for started workers.
Jev selected proof before implementation (1.0) over immediate bypass (0.0),
with cleanup eligibility, worker lifetime, and error precedence as specific
leads; that result is not executable evidence. This bundle retains the existing
COPY worker while those obligations are open.

The later [#1931 change](https://github.com/cntryl/cassie/pull/1931) lets a
clean check cover a native commit generation. Under
[#2096](https://github.com/cntryl/cassie/issues/2096), an idle, single simple
query can omit the negative COPY worker when a bounded prefix identifies
`SELECT` or `WITH`, recovery is healthy, and
`schema_cleanup_check_generation()` returns `None` at the preflight boundary.
The prefix only rules out streaming commands. Normal SQL parsing and
admission still determine statement semantics. A pending cleanup, an
unverified generation or an armed retryable refusal keeps the original
worker. A commit after the observation invalidates the clean generation for
the next sweep.

[#1630](https://github.com/cntryl/cassie/issues/1630) extends the clean-check
shortcut to a single `BEGIN` or `START TRANSACTION` from idle and to `SET LOCAL`,
`COMMIT` and `END` in an active explicit transaction. The shortcut observes
session state without waiting for the lock. Contention, failed or implicit
transactions, and a transaction sealed for commit retain the original worker.
The normal handler still parses and executes each command. Pending cleanup
keeps the original COPY worker. The existing storage-recovery admission rules
still apply.

Issue [#1277](https://github.com/cntryl/cassie/issues/1277) investigates a
bounded optimization of replay's postcommit maintenance. This document records
an implementation candidate and its proof obligations; it does not assert that
coalescing is implemented or qualified. Until the obligations below are met,
existing maintenance remains authoritative.

### Candidate and scope

For a standalone native replay with no observed column index, retain a Midge
Data-family read-write transaction beginning after the primary replay commit and
before either maintenance attempt. Capture the generation and the existing
column-batch and projection-hash debt bytes from that transaction's snapshot.
Run both existing artifact attempts and their failure diagnostics. In the
retained transaction, assert the captured generation and, independently for each
successful attempt, that artifact's captured debt bytes; delete only successful
artifacts whose debt existed at capture. Commit those deletions together with
existing synchronous maintenance options. A failed artifact's diagnostic
write must not be asserted or deleted by that transaction.

The no-index observation is an optimization route, not authority to omit debt,
column maintenance, or index publication. An indexed replay, a transactional
DDL storage scope, or an unproved route retains existing maintenance. If the
pre-work transaction cannot be acquired or admitted, select existing maintenance
without failing an already-committed replay. A known assertion conflict leaves
unresolved debt intact; it does not authorize a blind delete retry. Native
outcome-unknown continues to use the existing publication recovery fence and must
not be described as a rollback. Whether its handling preserves all current replay
acknowledgement semantics must be proven before implementation.

### Facts and unresolved proof

Published Midge 0.5.2 assertions compare the transaction's frozen snapshot and
reject a later sequence change on the asserted key, including change-and-revert.
This can fence generation and debt updates after the retained transaction starts,
including writes through an escaped native transaction. A late cleanup
transaction cannot detect earlier change-and-revert. Column incremental
maintenance can rewrite unchanged generation bytes as its own conflict fence;
an assertion spanning that write would conflict, so indexed cases are not
eligible for this candidate. A staged `AdapterTransaction` copies mutations to an
overlay and drops the native transaction; its native assertions do not survive
that handoff.

The candidate requires source review and deterministic evidence for all of the
following before runtime changes are selected:

- Normal and pending index creation, deletion and recovery coordinate with the
  replay collection gate through both the routing and actual column scan; a
  route observation never substitutes for publication validation. A raw writer
  that changes reserved index keys without generation or debt updates is a
  separate interop boundary: define the supported contract and preserve existing
  native read-write interop rather than assuming every raw key mutation is safe.
- Original generation and debt bytes represent the committed replay, and the
  cleanup assertion handles same-value rewrites, ABA, generation changes,
  collection drop/recreate, both partial-failure orders, public debt retry, and
  indexed work discovered after routing. Conflict or unknown leaves the
  committed replay and repair semantics intact.
- The retained native snapshot pins Midge resources until commit or drop. Bound
  or otherwise justify its lifetime across actual hash work, including stale
  metadata, cancellation, write stall, memory admission and panic paths. Existing
  eager hash work can scan the collection; do not infer a lifetime bound solely
  from a metadata row count. Release the owner on every exit.
- Delayed successful debt cleanup can extend reader fallback. Verify the
  observable state, index lifecycle and recovery across interruption and local
  restart, including strict and buffered replay. Do not claim a power-loss or
  cloud-loss result from a local process-death test.
- Measure full replay acknowledgement and foreground/native commit attempts with
  matched indexed and unindexed fixtures; label engine-wide WAL counters and
  background work. A saved cleanup transaction does not itself prove a saved
  filesystem sync or latency improvement.

The preceding points are acceptance work, not executable evidence. This proposal
does not change the published Midge dependency or on-disk debt format, downgrade
WAL durability, or alter strict replay.

#### Snapshot-owner limitation

Midge's transaction owns a snapshot pin, and its timeout handling warns but
retains that pin until the transaction closes; it does not provide a public
per-transaction expiry that would release it while synchronous hash maintenance
is still running. Cassie's hash path has no cancellation hook for such an owner.
An elapsed-time check after a blocking hash call is not a bound on retention.
The candidate therefore remains blocked until a scoped, reviewed owner-lifetime
mechanism or an exact conservative route is demonstrated. Stale-row-count
routing alone does not establish the bound. Any new persistent revision or
staged-assertion support requires its own documented contract and migration or
lifecycle proof; no unpublished Midge capability is assumed.

### Selected outcome for #1277 (2026-11-15)

Current post-write maintenance is retained unchanged. Every candidate above
that removes or coalesces a synchronous maintenance commit is still blocked by
an unresolved proof obligation recorded in this document and in
[#1277](https://github.com/cntryl/cassie/issues/1277): debt-attempt identity
and ABA, the unbounded snapshot pin of a retained transaction, raw reserved-key
writers, and staged-assertion propagation. No debt is skipped, deferred or
cleared differently, strict replay is unchanged, and no latency or sync saving
is claimed.

What is implemented is attribution, the issue's first acceptance criterion.
With the `replay-benchmark-observation` feature, each caller-thread native
commit attempt is attributed to exactly one source: the primary commit, column
batch maintenance, projection hash maintenance or time-series maintenance, and
local-sync or cloud-strict attempts inside a maintenance scope are counted as
maintenance barriers. The scope is entered inside
`complete_column_batch_maintenance`, `complete_projection_hash_maintenance` and
`rebuild_time_series_indexes_for_collection`, so the replay API, SQL commit and
repair callers are all attributed; the outermost maintenance scope wins. Without
the feature the scope is a no-op. The Tier 3 replay durability driver reports
these per batch for indexed and unindexed shapes.

Attribution limits: these are call attempts on the observing thread, not
physical syncs; background threads, staged overlays and suppressed commits are
excluded; one WAL sync can satisfy several attempts. Use the counts to decide
which maintenance path to prove first, not as a measured saving.

The remaining acceptance criteria (a reviewed debt, generation and repair
contract, deterministic index-lifecycle and restart tests for a changed
maintenance path, and matched latency comparison) apply to a future
optimization and stay open on #1277.

### Selected reduction: buffered intermediate hash rebuild commits (2026-11-15)

Supersedes "current post-write maintenance is retained unchanged" for the eager
projection hash rebuild only. The candidates above stay blocked; this one does
not depend on debt identity, a retained transaction or a format change.

**Change.** `rebuild_projection_hashes` commits, in order: delete the root,
delete obsolete row and range hash keys, write row-hash chunks, write
range-hash chunks, write the root. The first four now use the buffered policy;
root publication, the hash metadata update, the failure record and the debt
clear stay synchronous. `WritePolicy::buffered()` returns the buffered option
only for local storage. Cloud-background and cloud-strict return exactly what
`sync()` returns, so cloud behaviour is unchanged.

**Why it is safe.**

- This relies only on Midge's published external contract, not on engine
  internals. `cntryl-midge` 0.5.2
  `docs/user-guides/transaction-durability-contract.md` states that successful
  writes publish in admitted sequence order; that every engine tracks monotonic
  frontiers and "a write at sequence `s` has crossed a frontier once the
  frontier is at or above `s`"; that `sync()` crosses the local durable frontier
  at return; and that a `buffered()` write is kept across a process crash "only
  if the later fsync ran". A synchronous commit at a later sequence therefore
  places every earlier buffered commit at or below the local durable frontier.
  The engine source (`runtime/frontiers.rs`, sealed-segment sync in
  `wal/fs/writer_io.rs`) is consistent with that contract and was read only to
  check it; Cassie does not depend on anything the contract does not state.
- The durable state when the function returns is therefore the same as before:
  the synchronous root commit is the durability barrier for the whole rebuild.
- A crash before the root commit leaves a durable prefix of the same commit
  sequence with no root. Every such prefix was already reachable when all five
  commits were synchronous, so recovery and reader fallback see no new state.
- In-process visibility between commits is unchanged; buffered commits are
  applied locally. The collection write gate, generation check, durable
  maintenance debt and failure recording are untouched.
- Strict replay is unaffected: its primary commit stays synchronous and the
  acknowledgement still follows the synchronous root and debt-clear commits.

Jev selected this candidate (0.94) and flagged the prefix-durability assumption
(0.65); the published durability contract quoted above is what resolves it.
Power loss cannot be exercised by a process-level test, so the ordering claim
rests on that published contract, not on a test. The same contract bounds what
this change may assume: local disk loss still loses local-only data, and
nothing here applies to cloud policies.

**Evidence.** Reopen tests for a completed and an interrupted rebuild; with the
`replay-benchmark-observation` feature, the local durable frontier equals the
current sequence when the rebuild returns and its commits are observed as
buffered followed by synchronous root publication. The existing interrupted
rebuild, process-death replay and strict or buffered replay suites continue to
apply.

**Correctness coverage added (#1277).** Under both the strict and the
replayable replay profile: an unindexed projection publishes current hashes; a
scalar index that exists before replay, is created between batches, or is
dropped between batches still serves the replayed rows; an interrupted hash
refresh leaves durable debt and readable rows, and `retry_maintenance_debt`
restores current hashes; and after an interrupted refresh a restart on local
storage repairs the hashes. These are process-level tests; they do not exercise
power loss.

**Not changed.** Column batch maintenance, the stale-marking path for large
collections, time-series maintenance and both debt clears keep their existing
synchronous commits.
