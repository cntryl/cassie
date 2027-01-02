# Per-Database Midge Column Families

Cassie's `cassie-midge-layout-v1-0.1.0` baseline uses one physical Midge column family for each logical
database:

| Family | Ownership |
| --- | --- |
| `cf0` | Database registry and lifecycle records, roles, and global catalog/operational records |
| `cf1` | Cassie temporary and transient runtime state |
| `db-*` | One opaque, stable family for one logical database's rows, SQL catalog, and database-scoped recovery state |
| Midge `default` | Reserved compatibility family; Cassie does not use it |

The `db-*` name is generated once and persisted in `DatabaseMeta`. A logical
database name is not encoded in the physical family name, so future logical
renames do not require rewriting data. The database registry and lifecycle
journal live in `cf0`; each database's table, index, constraint, sequence, view,
routine, namespace, projection, deferred schema cleanup, and related recovery
metadata live with its rows.

Rows and database-owned derived state use the database family: scalar,
time-series, vector, full-text, column-batch, column-store, graph, hash, and
maintenance records. Relation catalog keys remain database-qualified inside
their owning family. `Midge::database_tx` is the routing boundary. A Midge
transaction can now commit one database's rows and catalog records together;
it still cannot span databases or combine a database family with global `cf0`
records.

Database creation journals the intended family before creating it and commits
the catalog record only after the family exists. Empty-only database drops use
the same journal so startup can finish an interrupted drop or remove an
orphaned create/restore family.

In cloud storage, the create intent must reach the cloud durable WAL frontier
before Midge publishes the native family. A drop retires the catalog and
in-memory owner, then waits for the catalog-removal commit to reach the cloud
frontier before requesting native family removal. Cassie submits both commits
with CloudAsync and observes normal background upload. If the wait fails or is
interrupted, it leaves the journal for startup recovery.

Once a drop's catalog commit is confirmed, SQL removes the retired database's
live catalog entries under the schema and family publication guards. A later
wait or cleanup error is still returned to the caller. A failure before
confirmed catalog retirement leaves the live entries in place.

Create and restore finalization open the registry write transaction under the
schema publication guard, after the private family is ready. The transaction
checks the target again and updates the current database list. Independent
creates can then publish both owners and the corresponding adapter entries
without a stale list update. SQL CREATE
uses the physical identity returned by that commit to prepare the public
namespace and register the live database, namespace and reserved graph
metadata. Each phase checks the persistent and adapter owners while holding
the expected family guard followed by the schema guard. If a drop retires the
family during creation, the late phase fails before it can register an old
owner or modify a replacement. Feedback, schema epoch updates and deferred
cleanup run outside these storage guards.

Before journaling an empty-only drop, Cassie holds the destination family's
publication gate from the emptiness check through retirement. Persisted deferred
cleanup for the destination blocks the drop with retryable SQLSTATE `55P03`
before the journal or registry changes. This allows existing readers to finish
and ordinary statement completion to reclaim the retired objects. A later drop
still requires the physical emptiness check. A raw native
write cannot enter that family after retirement is admitted. If Cassie has
already returned a writable native transaction for the family, DROP fails
before changing the catalog or physical data, even if the caller reports
having finished the transaction. The published Midge API exposes neither a
destination-specific writable lifetime and commit outcome nor an atomic
empty-family drop. After closing every old handle, reopen the storage
instance and retry against the recovered contents. Other database families
and read-only native handles retain their normal admission. If an already
journaled drop is interrupted after registry retirement, that family stays
closed to writers while startup finishes recovery. When the same logical
name has since acquired a replacement, startup verifies both physical identities
and exclusive registry ownership under the schema publication guard. It retires
only the old journaled family and preserves the replacement and its rows.
[#1538](https://github.com/cntryl/cassie/issues/1538)

A create retry can publish a new family while the first create intent is still
in the journal. During cold startup, Cassie checks the journal key against the
operation ID and validates the generated family identities. The recovered
registry must identify exactly one owner for the replacement family, under the
same database name, and no owner for the journaled family. A successful Midge
family listing must show the replacement present and the journaled family
absent. Cassie checks this evidence under the schema publication guard before
replaying any entry, so another pending operation cannot change the evidence.
A journal for a different database that claims either family makes ownership
ambiguous. For a proven replacement, Cassie removes only the obsolete intent
with the buffered write policy. The published family retains its identity and rows across
subsequent restarts. Ambiguous ownership, invalid records, and storage errors
fail startup.
This layout has not shipped. No migration utility is required: every
pre-0.1.0 Cassie directory must be recreated before use. The unique 0.1.0
marker prevents older development layouts, including any earlier v1 marker,
from being mistaken for this format. Startup rejects an older marker without
changing the stored data.

## CRB1 array shape encoding

CRB1 array payloads begin with a dimension count followed by each dimension's
length and lower bound, then a row-major element count and tagged values. The
zero-dimensional empty array differs from a SQL NULL field, and a NULL element
differs from a JSON document whose value is null. The decoder validates
dimension arithmetic and requires the shape product to equal the element count.
NULL elements carry a zero-length varint after their null tag.

CRB1 is the 0.1.0 row and array encoding. Existing pre-release stores must be
recreated; no migration utility or legacy row reader is selected. See the
[type contract](type-contract.md#selected-postgresql-array-shape-contract-2026-10-26).

## Logical database images

`Cassie::begin_database_backup` emits a bounded sequence of length-delimited
frames containing a versioned header, database-scoped catalog and recovery
entries, raw database-local entries from exactly one database family, and a
checksummed footer. The image excludes global roles, server metadata, temporary
state, global caches, and transient reports. `Cassie::begin_database_restore`
stages an opaque family. Restore validates the complete image and prepares its
catalog from that private family before the target can accept connections or
statements. The target database must be absent when restore publishes.

Version 1 image checksums cover catalog and data entries, not the header.
Version 2 images also checksum the encoded header. Neither checksum establishes
provenance or protects against intentional rewriting. Cassie database images
are not signed. Images that cross an untrusted channel require authenticated
transport or an external signing and verification workflow.

Pgwire exposes the same logical image stream through simple queries:

```sql
BACKUP DATABASE analytics TO STDOUT;
RESTORE DATABASE restored FROM STDIN;
```

These commands use `CopyOut`/streaming `CopyIn`, are administrative operations,
and are rejected inside explicit transactions and unsupported extended-query
paths. A cancel request ends either command with `57014`; a canceled restore
removes its staged database. Whole-server snapshots remain filesystem copies and therefore include
the dynamic database families together with `cf0` and `cf1`.

## Admission and logical image consistency

A `cassie-midge-layout-v1-0.1.0` marker is required before initialized storage is admitted.
A missing or incompatible marker rejects startup without repairing the marker,
creating fixed families or rewriting user rows. A genuinely empty default/fixed
family inventory can finish unpublished initialization; an unknown or opaque
family is not evidence of fresh storage, even when empty.

Logical database backups pin one committed Midge snapshot for the catalog and
all data pages. A data change before the first chunk rejects the stream. Once
the first chunk has been emitted, concurrent writes can commit while the backup
continues to read the captured state. The schema epoch, storage layout and
physical family must still match before each chunk and footer publication.
Consumers must discard partial bytes after rejection. Restore validates complete
framing before publication and rejects a target that became occupied during
upload or catalog preparation. Peer databases stay available while restore
prepares the catalog. Final publication validates the exact staged physical
family and commits the durable owner, imported allocator boundary, and schema
epoch together. Cassie installs that database's live records and invalidates
query caches under the catalog publication guard.
Restore writes the staged entries in commits of at most 5,000 entries or 1 MiB;
a larger entry has a commit of its own. Commits get smaller when the storage
memory budget cannot hold one of that size. The staged family is flushed after
every eighth commit, because all databases share the memory for unflushed
writes. Persistent storage waits for a flush for up to about 100 seconds at
each commit. In memory mode a restore reports a full store after four consecutive
write stalls. The final publication of a restore or a new database skips the
flush wait in memory mode. After any other error the session accepts no more
data and can only be aborted.
Abort uses Midge's discard-unflushed drop for the unpublished staging family
and is idempotent after cleanup. See [storage qualification](storage-recovery-qualification.md)
for finite witnesses and explicit deployment boundaries.

Database images carry the 0.1.0 layout marker. Restore rewrites catalog and
database-qualified recovery records, including extension owners and schemas
and stored view binding databases, to the target database. Quoted local
identifiers retain their case. Restored views select their stored routine
identities within the target database. Restored index definitions and pending
publications use the target's catalog keys. Restore retains assigned index OIDs
and persists any legacy collision reassignment before registering the target.
Database-local row and sidecar keys retain their physical identifiers. Restore
finishes the drops that waited for a reader at the time of the backup, so their
tables, indexes and views are not in the restored database. Advancing
the durable allocator past those imported identities prevents their reuse after
restart.
Images carrying an earlier pre-release layout require recreation from a 0.1.0
store.

`CREATE DATABASE IF NOT EXISTS` can resume publication of a database whose
durable registry entry survived an interrupted create. It completes live
registration and missing built-in namespaces on that physical owner and keeps
existing namespace identities. `DROP DATABASE IF EXISTS` also resolves the
durable registry. It checks and retires the selected empty physical family even
when the live catalog has yet to register it.
