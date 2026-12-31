# Storage lifecycle and recovery qualification

This record defines the finite single-node Cassie obligations selected by
[#771](https://github.com/cntryl/cassie/issues/771), after prerequisite #751.
The qualification baseline is `3b03dd4db34ac88f533501d0484ecdc3cf223a2e`.
The 0.1.0 Cassie layout marker is `cassie-midge-layout-v1-0.1.0`; each database's
catalog records share its row family. Earlier unreleased Cassie layouts are
rejected and require a fresh data directory; there is no in-place migration.
Image framing, journals and the direct Midge API remain
authoritative at their documented boundaries.
Named witnesses qualify their exercised boundaries, rather than every possible
interleaving or deployment profile. Full ordered validation and exact-head hosted
checks remain publication requirements.

## Concurrent database creation

Cassie uses the published Midge 0.5.3 package. When a native column-family
create drains a pending strict write and leaves an unfenced WAL group in flight,
the native barrier returns `WriteStall` before publishing the family. The caller
can submit a new create after the group settles. Cassie propagates
`StorageRetryKind::WriteStall` at that boundary. An earlier lifecycle intent
can already be durable. Recovery checks its recorded physical identity against
the published owner before retiring it. Native `Internal` remains terminal and
`OutcomeUnknown` requires reconciliation after recovery.
[Upstream fix and controlled regression](https://github.com/cntryl/midge/pull/1048)

The package regression `should_return_retryable_create_when_drain_starts_strict_group`
holds the native sync and checks that the physical family is absent from the
Midge manifest before retry. Cassie's
`should_preserve_concurrent_database_creates_across_retry_restart` coordinates
two real creators with a catalog-finalization barrier. A worker whose create
returns early joins the barrier after receiving its error. Before retrying the
losing create once, the test checks that the logical database name has no
registered metadata or routable handle. It then compares both physical owners
and their distinct sentinel values at the same key across a local reopen.
The native-writer unit fixture holds an issued native write while a creator
reaches the physical CREATE boundary, then commits and flushes the old
family before releasing the creator. The isolated `native_wal_background`
integration fixture holds the released Midge 0.5.3 flush worker at its
pre-build failpoint and requires a real physical CREATE to finish before
releasing that worker. It accepts an initial typed conflict or stall only
while the new logical name remains unpublished, then makes one explicit
retry. Both cases verify physical database identities and database-specific
strict-write sentinels across a local reopen.

These controls cover [#1188](https://github.com/cntryl/cassie/issues/1188)'s
native and background writer overlap during local database creation. Physical
power-loss and real-provider durability remain under
[#1271](https://github.com/cntryl/cassie/issues/1271).

## Qualification obligations

| Obligation | Qualification owner and finite disposition |
| --- | --- |
| STO-01 | `midge_baseline_database_families` and catalog duplicate-name restart witnesses exercise stable opaque owners; each database's rows and catalog share its family, while `transactions.rs` keeps transactions within one physical family. |
| STO-02 | `midge_layout_bootstrap` plus `layout_marker_admission` reject old, corrupt and missing markers before bootstrap mutation. Initialized empty and populated storage retain exact family contents on rejection, including absent `cf1`. Only empty default/fixed `cf0`/`cf1` inventories qualify as unpublished initialization; unknown or opaque families, even empty, do not. |
| STO-03 | `schema_operation_recovery` and `index_publication_recovery` exercise journal replay, rejected intent and interrupted publication; recovery preserves newer owners rather than silently resetting storage. |
| STO-04 | `column_name_reuse_resolution` exercises rename/drop/re-add field identities and declared carriers; schema recovery witnesses cover interrupted field maintenance. |
| STO-05 | `schema_epoch_safety` exercises retained schema snapshots and deferred cleanup. The separate query-plan cache semantics version remains its own binding compatibility fence. |
| STO-06 | `storage_integrity` exercises failed commit atomicity. `documents/commit.rs` commits rows, generation, maintenance debt and data epoch in the same data transaction. |
| STO-07 | `index_publication_recovery` exercises prepared scalar, column and vector publication visibility and replay. |
| STO-08 | `documents/commit.rs` retry-policy units distinguish conflict, stall, fenced writer and attempt exhaustion. Prepared sourced-vector replay witnesses count provider calls; providers are not rerun by storage commit retries. |
| REC-01 | Column missing-segment restart and domain missing-manifest restart witnesses exercise complete fallback followed by rebuild. Partial derived results are not authoritative rows. |
| REC-02 | `vector_write_path` exercises provider/constraint failure, prepared-intent replay, version/digest/staging validation and source-generation fencing. The prepared payload, rather than a new provider request, owns replay. |
| REC-03 | `analytical_projection_recovery` and expression-rollup restart witnesses exercise durable debt after a committed source write. |
| REC-04 | `database_image_generation` checks that a paged image restores the original rows after an atomic source update. It also checks refusal after mutation before the first chunk, DDL after catalog capture or physical-family replacement. Snapshot mutation and manifest generation witnesses remain the filesystem-image owners. |
| REC-05 | Database-image framing probes reject bad magic/version/count/hash, truncated or reordered frames, missing header, extra footer bytes and invalid lengths. Rejected prefixes never publish. Abort flushes uniquely owned disposable staging before Midge safe-drop and retains session ownership if cleanup errors. A database published while upload is staged must survive a rejected restore. Creation finalization also reads target absence in its publication transaction, so a creator journaled before a successful restore cannot overwrite that restore. |
| REC-06 | `snapshot_restore` exercises nested paths, symlink aliases, invalid manifests and partial-copy cleanup while preserving the source. |
| REC-07 | Projection replay witnesses exercise duplicate/concurrent/out-of-order events, batch duplicate IDs and monotonic checkpoints. Replay and checkpoint ownership remain in `app/replay.rs`. |
| REC-08 | `storage_config.rs` selects one of two commit policies: `Buffered` on local and memory storage and `CloudAsync` on cloud storage. An acknowledged write is visible but not yet durable: on local storage a process or machine crash can lose the last commits that were not yet written to disk; on cloud storage a commit is on the local cache's disk when it is acknowledged, and losing that cache loses the commits that were not yet uploaded. A lost commit is lost as a whole, and the commits before it stay. Requests for synchronous durability, and a cloud configuration that asks for it, are refused. Local restart witnesses qualify adapter-visible integration. Midge WAL, lease and manifest internals remain external. |

The mixed-generation streaming defect was reproduced with 300 rows and one
atomic update: the old implementation restored 256 old and 44 new values despite
valid count/hash framing. The durable record is
[#771's confirmed-defect comment](https://github.com/cntryl/cassie/issues/771#issuecomment-6039621934).
The fix rejects a changed captured schema epoch, database data epoch or physical
owner before chunk admission and footer creation, including a check after catalog
capture. A partial chunk is not a completed backup; callers must discard rejected
streams. A finished coherent image remains usable after later source changes.

The same qualification found unflushed staging could prevent abort and that
missing markers were silently recreated on initialized storage. Safe cleanup now
flushes before Midge safe-drop, without force-discard or treating `Busy` as a
license to destroy a family. Marker validation runs before fixed-family creation,
registry replay or data admission. These are existing-contract corrections,
not migrations or new persistent formats.

External detached signature verification and expected signer identity remain the
operator-owned procedure in [snapshot restore](snapshot-restore.md). Local
checksums do not authenticate provenance. Cloud profiles, Linux native readiness,
operational soak drills and authenticated deployment qualification are not
promoted by this finite local record. Failed-cleanup retry retention is a source
law; successful prefix cleanup and repeated abort have executable witnesses,
but no fabricated runtime fault-injection proof is claimed.

## Midge 0.12.0 fresh-store boundary (2026-12-31)

Midge 0.12.0 introduced database FORMAT 12 with SST V12. Cassie uses
`cntryl-midge` 0.12.1, which keeps both formats, so a store written with 0.12.0
needs no change. It refuses every store older than 0.12.0 with a compatibility
error and leaves its files as they are. There is no in-place upgrade and no
rollback. This is intentional.

Before starting this version:

1. Keep the old directory or cloud prefix, and its matching old binary.
2. Select a new empty `CASSIE_STORAGE_PATH`, or a new cloud prefix.
3. On cloud storage, enable object versioning on the bucket or container. Tables
   are selected by object version. Without versioning a new database fails to
   start. Provider version history can keep the bytes of deleted objects, so set
   a retention rule for old versions that suits the deployment.
4. Rebuild projections from the event stream, or export with the old binary and
   import into the new store. Do not copy files between the stores.

Recovery after a crash also changed. Midge 0.11 replayed every record that had
reached the operating system, so a killed process usually lost nothing. Midge
0.12.0 recovers exactly what its last sync covered. On local storage a killed
process now loses the acknowledged commits after that sync, as a power loss
always did. Transactions stay whole, and a projector continues from the recovered
checkpoint. A clean shutdown loses nothing.

## Midge 0.5.1 fresh-store boundary (2026-10-30)

The locked `cntryl-midge` dependency was 0.5.1. Midge 0.5.0 introduced
database FORMAT 9 and SST V5; 0.5.1 retains those formats. Its cloud layout
uses metadata layout v2, WAL publication catalog v3, lease v4 and
initialization sentinel v3. Midge rejects older local formats without
mutation and provides no in-place upgrade from 0.4.x. Cassie's logical layout
marker is now `cassie-midge-layout-v1-0.1.0`; the 0.1.0 epoch does not make an older
Midge store compatible.

Use a new empty `CASSIE_STORAGE_PATH` or cloud prefix for a current deployment.
To carry forward an existing 0.4.x deployment, stop writes, shut down with the
matching old binary, and retain a verified copy of the full old directory or
prefix. Export logical data with the old binary, then recreate the schema and
import into a fresh store with the current binary; applications may instead
rebuild projections from their authoritative event stream. Never copy old
FORMAT, WAL, SST, lease, catalog or metadata files into the new store or edit
the FORMAT marker. Verify application contents, reads, writes and restart
recovery before cutover. Binary rollback against the new store is unsupported:
restore the preserved store with its matching old binary and reconcile writes
accepted after cutover separately.

Cassie does not provide a migration utility or claim a qualified deployment
migration or cloud-provider profile. This record selects fresh stores and
documents the operator boundary only.

## Historical Midge 0.4.1 checkpoint (2026-10-17)

Cassie selects the published `cntryl-midge` 0.4.1 release for fresh stores.
Midge requires database FORMAT 8, SST V4, cloud WAL catalog v3 and cloud lease
metadata v3. Stores created with the former 0.3.2 dependency are not compatible;
there is no in-place upgrade. As of this 2026-10-17 snapshot, Cassie's own
logical layout marker was unchanged.

For a fresh deployment, select a new empty `CASSIE_STORAGE_PATH` (or a fresh
cloud prefix) and retain the old store separately. Do not delete the old store
or copy its WAL, catalog, lease or metadata files into the new store. Existing
data requires logical export with the old binary and import into a new store,
followed by application-level verification before switching traffic. This
checkpoint adopts fresh stores only; it does not implement or qualify a
migration utility, migrate an existing deployment, or qualify a cloud provider.
See the [Midge 0.4.1 migration guide](https://github.com/cntryl/midge/blob/v0.4.1/docs/operations/migration-guide.md#032-to-040).

Midge's `OutcomeUnknown` means a write may already be committed despite failed
acknowledgment. Cassie returns a terminal storage error with reconciliation
guidance. It must not become an automatic write retry because its message
contains “write conflict”. Only the typed `WriteConflict` variant licenses that
retry; corruption and other terminal variants remain terminal regardless of
message text. The existing bounded conflict/stall retry policies are retained.

Validation evidence and remaining compatibility failures are recorded in
[validation](testing/validation.md).
