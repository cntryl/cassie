# Psycopg graph composite qualification

This is an explicit client qualification workflow for the selected graph type
contract (#1268), using Psycopg 3's public `CompositeInfo` and
`register_composite` APIs. Cassie is pre-release. The five-invariant workflow passed on
2026-11-16; exact source, command, versions and output are in the
[qualification record](graph-v060-qualification.md#native-paths-and-real-clients-1268). The source-backed Jev decision
selected this workflow over expanding SQLx's catalog resolver. SQLx's native
graph composite discovery remains unsupported; builtin scalar graph results
have their separate existing tests.

Cassie exposes each composite's type OID and array OID through `pg_type`, and
its fields through `pg_attribute` joined on `attrelid_oid = typrelid` and ordered
by `attnum`. The qualification registers key parts, element references and then
paths, in dependency order, using those actual identities and field types. It
uses Psycopg's own record and array dumpers/loaders; no handwritten binary or
text codec, hardcoded OID or private adapter API is supplied. The selected
workflow supplies catalog metadata explicitly rather than using the broader
`CompositeInfo.fetch()` discovery query, whose PostgreSQL catalog assumptions
are outside Cassie's current finite contract. See the
[Psycopg composite documentation](https://www.psycopg.org/psycopg3/docs/basic/pgtypes.html).

It is a local tool, run by hand against a fresh memory-mode server; no Cargo
test, benchmark or workflow invokes it. From the repository root:

```sh
python3 -m venv target/graph-client-venv
target/graph-client-venv/bin/python -m pip install -r tools/graph_psycopg/requirements.txt
CASSIE_STORAGE_MODE=memory CASSIE_ROOT_PASSWORD=qualify CASSIE_PGWIRE_LISTEN=127.0.0.1:55432 \
  cargo run --locked --release --bin cassie &
CASSIE_GRAPH_PORT=55432 CASSIE_GRAPH_PASSWORD=qualify \
  target/graph-client-venv/bin/python tools/graph_psycopg/qualify.py
kill %1
```

The assertions cover prepared text and binary parameters, text and binary
results, path arrays, zero-hop paths, a one-hop path spanning two vertex
mappings, nested punctuation/backslashes/Unicode, exact bigint extrema and UUID
keys, Describe result OIDs from the live catalog, typed key access and ordered
steps. Invalid path shape must return `22023`, and a later query on the same
connection must succeed. The path parameters are real driver composite objects.
The fixture inserts both bigint endpoint rows, the UUID target and matching
UUID edges before using the existence-checking graph constructors. A graph
query checks both heterogeneous connections, in addition to exact row/key
checks. The whole-path round trips transport paths constructed from those
references. A separate probe reads native heterogeneous one-hop and zero-hop
paths emitted by `GRAPH_TABLE` in both result formats, verifies their composite
type, exact values and Describe OID, then rebinds those returned objects through
prepared text and binary parameters. These probes do not qualify storage image
recovery.

Source identity, actual command outcome and Python/Psycopg versions must be
recorded by the assembler after execution. The executed receipt uses Python 3.12.13, Psycopg 3.2.13 and libpq 17.6.
Catalog name parameters are explicitly cast to TEXT; generic unknown-parameter
inference over these virtual catalog joins is not qualified. Existing clone restore semantics remain unchanged:
restored databases have fresh identities, graph definitions are recreated, and
source references fail `42704`; identity-preserving restore/remapping is not an
offered workflow (#1327).


Those receipts predate the move into `tools/`: they ran the same script through
the former `qualification_graph_psycopg` Cargo example. The rerun on executable
source `58e6c96e` with `--profile test` passed all five client invariants using
Python 3.12.13, Psycopg 3.2.13 and libpq 17.6. [Actual command/log and registration evidence](evidence/replay120-2026-11-16/README.md)
are retained separately from the earlier release-profile record.
