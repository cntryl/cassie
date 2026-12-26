# Cassie 0.1.0 Release Baseline

Cassie has never been released. The package version in `Cargo.toml` is reset to
`0.1.0`; the earlier `0.2.0` value and the former v0.3 Projection Store/v0.4
Query roadmap labels were unreleased development planning. Cassie 0.1.0 is the
actual starting baseline for the selected MVP. It is a planned release
baseline, not evidence that a release has already been published or qualified.
The repository had no local/remote tags or GitHub releases on 2026-10-30.

Local qualification recorded before this reset applies to its recorded
candidate tree only. It does not qualify the new 0.1.0 package and format
identifiers; the exact release commit still needs its own ordered gate.

The [Product Roadmap](product-roadmap.md) owns the MVP scope and release order.
The package version remains the release version authority. The next feature
releases are v0.2.0 Query and Retrieval, v0.3.0 Composite Types and JSON
Recordsets, v0.4.0 Named Enum Types and v0.5.0 Authoritative Columnar Tables. Production readiness remains a separate qualification gate, not a
feature milestone.

## Cassie-owned persistent formats

Cassie-owned durable format identifiers start at version 1 for this baseline:

- row blobs use `CRB1`;
- column-batch manifests, row-ID chunks, and field chunks use `CBM1`, `CBR1`,
  and `CBC1`;
- graph adjacency, full-text state, vector-index state, HNSW records, rollup
  definitions, time-series indexes, projection manifests, verification hashes,
  and snapshots use format version 1;
- database images use format version 1;
- the fresh Cassie storage epoch is identified by
  `cassie-midge-layout-v1-0.1.0`.

This reset changes Cassie-owned identifiers only. Dependency versions, Midge's
database and SST formats, and the PostgreSQL wire protocol version retain their
own owners and numbering.

## Existing pre-release data

Pre-release Cassie storage and snapshots are not compatibility inputs for
0.1.0. Cassie rejects stores with prior layout markers before modifying them,
and snapshot restore rejects the former version-2 manifest. Create a fresh
storage directory and new snapshots for 0.1.0; there is no in-place migration
from unreleased development formats.


## Pre-release format and API policy (2026-11-10)

Cassie is unreleased. Cassie-owned storage formats, snapshots and Rust API
shapes from earlier development builds are not compatibility inputs. Do not
require old-reader fencing, in-place migration, downgrade support, or repair of
pre-release data. A pre-release format change may require a fresh storage
directory and new snapshots. This supersedes the v0.2 compatibility transition
selected on 2026-11-04 and the implementation plan in
[Storage Compatibility Transition](storage-compatibility-transition.md).

v0.2 features use the current format directly; they do not advance a marker to
preserve access by an earlier Cassie build. The current build must validate its
own records and pass restart, recovery and image round-trip checks. Unknown or
malformed records that the current build encounters still fail deterministically.
Midge database and SST formats remain owned by Midge, and PostgreSQL wire
protocol behavior remains governed by its separate contract.

## Statements that earlier builds accepted

These statements were accepted by earlier builds and are now refused, as in PostgreSQL
([#2357](https://github.com/cntryl/cassie/issues/2357)):

| Statement | SQLSTATE | Write instead |
|---|---|---|
| `INSERT ... ON CONFLICT ... DO UPDATE SET n = n + 1` | `42702` | `SET n = t.n + 1` or `SET n = excluded.n + 1` |
| Any write that uses a bare column name which two of its relations have | `42702` | The name with its table or alias |
| `SELECT x AS n, * FROM d ORDER BY n`, where `d` has a column `n` | `42702` | `ORDER BY x` or `ORDER BY d.n` |
| `SELECT ... UNION SELECT ... ORDER BY` a name that is not an output, or an output in another letter case | `42703` | The output name as it is declared |
| `SELECT ... UNION SELECT ... ORDER BY t.id` | `42P01` | The output name without a table |
| `SELECT tw.v FROM "TW"` | `42P01` | `SELECT "TW".v FROM "TW"` |
