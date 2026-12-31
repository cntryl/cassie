# PostgreSQL parity

One command decides parity. It compares a Docker-hosted Cassie, built from the
checked-out commit, with Docker-hosted PostgreSQL 19.0 pinned by image digest.
Both servers get the same CPU and memory limits, fresh volumes and durable
local storage, and both are reached over pgwire. In-process benchmarks find
costs; they never decide parity.

```sh
python3.12 -m venv target/parity-venv
target/parity-venv/bin/pip install -r tools/parity/requirements.txt
target/parity-venv/bin/python -m tools.parity            # full run: the ship bar
target/parity-venv/bin/python -m tools.parity --quick    # one profile, one trial: for iterating
target/parity-venv/bin/python -m tools.parity --writes-only                              # only the write cases
target/parity-venv/bin/python -m tools.parity --writes-only --write-case update_by_key   # one case; repeatable
```

The run builds `cassie-parity:<HEAD>` from a clean checkout; pass
`--cassie-image` to reuse an image. It needs Python 3.12 and a Docker daemon
with CPU, memory and swap limits and room for two 2-CPU, 4-GiB servers. Use an
idle machine for a full run. The report goes to `target/parity/report.json` and
records the verified PostgreSQL version and image. The exit code is 0 only when
correctness and performance pass.

## GitHub Actions qualification

Dispatch **Verify PostgreSQL parity** on the source revision to qualify. Its
full gate runs this harness on native Ubuntu ARM64 with Python 3.12 and the
pinned dependencies. It requires Docker CPU quota, memory and swap controls.
The checked-out tree builds the Cassie image by default.
To reuse a published image, supply its `sha256:...` digest as
`cassie_image_digest`. The workflow verifies the image's revision label
against the checked-out commit and requires Linux ARM64.

Download the `postgresql-parity-*` artifact for the report, harness output,
source and runner provenance, and Cassie image identity. The parity step has
a shorter timeout than the job so the uploader can collect available evidence
on failure or timeout. A canceled job or lost runner can interrupt the
upload. Pull requests that change the workflow or harness run focused unit
checks. Qualification requires a completed full dispatch and a passing
parity verdict. [Verify PostgreSQL parity](../../.github/workflows/verify-postgresql-parity.yml)

### Same-host Cassie RBAC comparison

Dispatch the same workflow with `rbac_cassie_pair=true` to run its reviewed,
pinned control and candidate. The harness verifies both checkouts and their
matching `Cargo.lock` files. Both commits build plain ARM64 images from their
checked-out Dockerfiles. Three trials run fresh pairs of Cassie containers on
the same runner, each with 2 vCPU, 4 GiB, and a 256 MiB query budget. The
seed-42 scale-1 RBAC reverse-permission lookup and indexed lookup each get five
warmups and 100 alternating request pairs per trial in simple and reused
prepared protocol. The client checks every result against the fixture oracle.

`rbac-cassie-pair.json` retains source and image identities, the effective
container limits, the checked samples, per-side pgwire counters, and pooled
latency summaries for a complete comparison. Both plain images contribute one
snapshot per side before and after each warmed batch. Build logs stay in runner
scratch.
A completed comparison reports the effect of a Cassie change. The full
PostgreSQL 19 dispatch decides parity.

## 1. Correctness

Correctness runs on the 2 vCPU, 4 GiB profile and stops the run when anything
fails.

- **SQL corpus**: every cell in `crates/cassie-e2e/tests/corpus/postgresql18/`
  (`bootstrap`, `returning`, `boolean` and `scalar-receive`) runs on both
  servers in each listed mode: simple text, or extended protocol with text or
  binary results. Status, SQLSTATE, command tag, column descriptors, prepared
  parameter types and raw row bytes must match. Rows compare in order when the
  cell says so, otherwise as bags.
- **Workload answers**: the `sales`, `rbac` and `accounting` workloads load on
  both servers. Each of their 14 queries must return the rows that the
  workload's independent Python oracle computed.

### Cassie columnar answers

```sh
target/parity-venv/bin/python -m tools.parity --columnar-correctness
```

The supplement for [#1864](https://github.com/cntryl/cassie/issues/1864) runs the
four sales and five accounting queries on one fresh Cassie server. Two schemas
receive the same seeded rows and indexes. Only `sales_line` and `gl_posting`
use columnar storage in the alternate schema. Both arms must return the
independently computed ordered rows and matching output descriptors.

`target/parity/columnar-correctness.json` records the image identity, observed
`pg_class.relam` in each schema, result checks and any SQL or setup errors.
Plain `EXPLAIN` output shows the planned path. The report marks unavailable
plans and records their errors. The command exits 1 on a setup, layout, row
or descriptor failure. The timed PostgreSQL 19 run continues to use its own
report and 14-query decision.

### Cassie RBAC graph answers

```sh
target/parity-venv/bin/python -m tools.parity.rbac_graph
```

This supplement uses the existing seed-42, scale-1 application RBAC fixture in
one Cassie instance. It checks effective permissions, a granted permission,
an ungranted permission, a user without membership, and reverse permission
lookup through both relational SQL and the registered property-graph queries.
The graph maps the same vertices and edges as the relational tables.

`target/rbac-graph-correctness.json` records the image identity, setup outcomes,
the complete ordered rows and independent expected rows, and any mismatch or
SQL error for each arm. This correctness check has its own command and receipt.
The standard PostgreSQL 19 decision still uses its existing 14 queries.

### RBAC wire-cycle diagnostic

The existing **Verify PostgreSQL parity** workflow option `rbac_phases` compares
the 194-row reverse permission query and a one-row indexed lookup using the
same verified simple and reused prepared requests. The benchmark-observation
Cassie image takes a process-wide pgwire snapshot before warmup. Its reads
before and after the measured batch may retry until the terminal ReadyForQuery
flush is recorded. It checks the protocol message shape and requires one
complete decoded Query or Bind cycle per verified reply.

`rbac-phases.json` retains the raw cycle counters and means per checked request.
The four adjacent intervals cover decode to dispatcher worker return, worker
return to result delivery return, delivery return to the ReadyForQuery write,
and that write through successful flush. Follow-on frontend reads count ready
first polls separately from waits that yielded. They use the bounded frontend
reader and include any response flush before the tag wait. Those intervals and
the existing worker observations sit inside the cycle, so report them
separately from the four adjacent intervals. The recorder stores no SQL or row
values. The regular parity run uses the existing non-observation image.

### Plan cache under projection commits

```sh
target/parity-venv/bin/python -m tools.parity.plan_cache_qualification
```

The #1871 driver loads scale-1, seed-42 RBAC and uses two independent simple
pgwire connections. For each registered read it rotates idle, commit, and
rollback through fifteen cycles per action after three warmups. The report
retains all ordered answers, first and steady latencies, separate writer
stages, and the final verification of exactly the committed writer events.
Run a candidate image and an unchanged control image on the same host with
separate output paths before drawing a timing conclusion.

The plan-cache driver also opens a loopback REST listener on the disposable
Cassie instance. It authenticates once and samples the counters immediately
before and after each measured read, outside the timed interval. The report
separates the entry-count gauge from hit, compile-miss, L1, L2 and promotion
deltas. It rejects incomplete counters, resets and result-cache hits. Retained
plan bytes are unavailable in this snapshot. PostgreSQL 19 parity and the
remaining #1871 invalidation matrix have separate acceptance criteria.

## 2. Performance

The 14 workload queries run on one baseline profile: 2 vCPU with 4 GiB for each
server, and a 256 MiB query budget for Cassie. The run uses 3 trials on fresh
server pairs, and the second trial reverses start and load order. Each query is
timed in two protocols, because drivers and poolers use both and they take
different paths through the server:

| Protocol | One timed request |
| --- | --- |
| `simple` | the query as one text message |
| `prepared` | `Bind`, `Describe`, `Execute` and `Sync` of a statement prepared once |

In each protocol a query gets 5 checked warmups, then 100 alternating request
pairs, and every response is checked. `report.json` keeps them apart as
`cpu2-mem4096-simple` and `cpu2-mem4096-prepared`.

A query passes when Cassie matches or beats PostgreSQL at both p50 and
nearest-rank p95, pooled over all trials and within at least two of the trials.
**Parity means every query passes in both protocols.** There is no noise
allowance. The table also prints the geometric mean of the Cassie to PostgreSQL
ratios per protocol. Use it to see progress between runs; it decides nothing. A `--quick`
run uses 1 trial and 20 pairs, and never counts as parity.

## 3. Writes

The write cases are timed after the read queries, on the same profile. Each one
reports p50, nearest-rank p95 and the ratio of Cassie to PostgreSQL at both.

**Write cases are reported and do not decide parity.** This is a decision
(#2067) and it has one place to change: `WRITES_DECIDE_PARITY` in `writes.py`.
With `True`, parity also needs every write case to leave the right rows and
Cassie to match or beat PostgreSQL at `synchronous_commit = off` by the rule of
the read queries.

Cassie answers `COMMIT` before the data is synced, by design. Each case is
therefore timed on three arms, and every PostgreSQL number carries its setting:

| Arm | Commit |
| --- | --- |
| Cassie | buffered: answered before the sync |
| PostgreSQL, `synchronous_commit = off` | the same promise |
| PostgreSQL, `synchronous_commit = on` | its default: answered after the sync |

Every case writes `sales_line` from the `sales` workload, with its primary key,
three foreign keys and `(region_id, day_id)` index. Each arm loads its own copy
of the workload in its own schema, so it starts from the same 12,000 lines. The
two PostgreSQL arms share one server and take separate turns.

| Case | One timed sample |
| --- | --- |
| `event_1_connection` | five exchanges: `BEGIN`, `SET LOCAL`, one inserted row, one checkpoint update, `COMMIT` (#1630) |
| `insert_1_row`, `update_by_key`, `delete_by_key` | one autocommit statement |
| `upsert_1_row` | `ON CONFLICT DO UPDATE` of a loaded row |
| `upsert_100_rows` | the same for 50 loaded and 50 new rows |
| `insert_100_rows`, `insert_1000_rows` | one multi-row `INSERT` |
| `copy_10000_rows` | `COPY ... FROM STDIN` in CSV into the loaded table |
| `update_from_100_keys` | `UPDATE ... FROM (VALUES ...)` with 100 keys |
| `event_{4,8}_connections_one_table` | the event from each connection, into one table, each with its own checkpoint row |
| `event_{4,8}_connections_separate_tables` | the same, but each connection has its own schema and tables |

How the cases are kept comparable:

- **Fresh servers for every case and trial**, so that no case inherits another's
  data, dead rows or background work. Server start order alternates.
- **One client and one protocol.** Each statement that has parameters is
  prepared once per connection, with typed `int4` and `int8` values in binary.
  `BEGIN`, `SET LOCAL` and `COMMIT` use the simple protocol. The read queries
  are different: they bind on the client and use the simple protocol only.
- **What a sample times.** A connection builds all its requests and converts
  their parameters before it sends the first one. The clock covers libpq calls
  on ready bytes: sending them and reading the answers. The client work left in
  a sample is libpq framing and parsing the messages and one Python call for
  each exchange. Row counts and statuses are checked after the clock stops.
- **Back to back.** Each arm sends its requests as one block with nothing built
  in between, so that a server's own work after a commit is part of what its
  next request sees. The arm that goes first rotates, and over three trials
  each arm takes every turn once.
- **Warm-up and samples.** Each connection sends 5 untimed requests, then 100
  timed ones in each of 3 trials. `insert_1000_rows` takes 50 and
  `copy_10000_rows` 20. A `--quick` run takes 20 everywhere, in 1 trial.
- **Several connections** each run in their own process, so the client does not
  take turns between them, and they start timing together.
- **Rows.** Every response must report the expected row count. After the case,
  `sales_line` and the checkpoint table of each arm are compared row for row
  with the rows worked out from the requests, so the servers hold the same data.

A case that a server refuses or answers differently shows `FAILED` with the
reason, gets no numbers for that arm and does not stop the other cases. A
`--writes-only` run writes `target/parity/writes.json` and exits 1 on any such
case; in a full run the report is under `writes` in `report.json`.

## Tests and fixtures

```sh
target/parity-venv/bin/python -m unittest discover -s tools/parity/tests -t .
```

The tier3 application benchmark embeds the same seed-42 workloads as
`crates/cassie-e2e/benches/tier3_application_queries/fixtures.json`. When a
workload changes, regenerate that file and update `FIXTURE_SHA256` in the
benchmark:

```sh
python3 -B -c "from dataclasses import asdict; import json, sys; from tools.parity.workloads import sales, rbac, accounting; sys.stdout.write(json.dumps([asdict(m.build(1, 42)) for m in (sales, rbac, accounting)], sort_keys=True))" \
  > crates/cassie-e2e/benches/tier3_application_queries/fixtures.json
```
