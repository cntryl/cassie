# Diagnosing a slow projector write

Start with one projector event. It appends a row and advances a checkpoint in
one replayable transaction. The fast diagnostic runs the same five pgwire
exchanges on a warm connection against fresh in-process Cassie servers.

```sh
python3 tools/projection_write_diagnose.py
```

## Storage work before native publication

The [single-commit change](https://github.com/cntryl/cassie/pull/2698)
leaves the buffered WAL append, row and index preparation, and the pgwire
exchanges on the request path. A macOS sampling run used the built server
from that change, a warm connection, and 8,000 indexed row-plus-checkpoint
transactions. The client verified all resulting rows and the checkpoint.
Median exchange times were 105 µs for `BEGIN`, 112 µs for `SET LOCAL`,
152 µs for `INSERT`, 171 µs for `UPDATE`, and 286 µs for `COMMIT`. The
sampled stacks include write descriptor construction, point reads and
scans for table metadata, and the adapter's native mutation staging. These
are local diagnostic observations under sampling.

The next [#1630](https://github.com/cntryl/cassie/issues/1630) increment
shares the fresh metadata reader used for a table's validation schema and
physical storage mode. Descriptors and other metadata keep the read
authority chosen for the statement or transaction, including Repeatable
Read and staged DDL. Within a native transaction, the adapter can move
already-owned write buffers into Midge. Staging that also feeds a private
overlay retains its own copy. Index invalidation and row history still
follow successful native staging. Compare work per publication first and
alternate the same warmed workload on the two builds for latency.

Jev selected these two changes together at 0.95 and flagged a wholesale
snapshot substitution at 0.90. The cases to verify are effective schema
visibility, current descriptors under Repeatable Read, and staged writes
that roll back or publish in a later transaction.

## Reading the diagnostic

Cargo builds the optimized observer once and reuses its cache on subsequent
runs. Each of four cases uses two warmups and five measured transactions. It
uses real Midge in memory and on local disk, each with either zero or 512 rows
seeded before warmup. The growing table exercises both sides of the eager hash
rebuild threshold. The one-row checkpoint table stays small throughout.

Read the exchange medians first. For each prepared write, the worker lines
report calls and execution time for Bind planning, result description and
execution. If `COMMIT` dominates, inspect the time in post-commit work and
native commit calls, and how many native
calls requested each policy. A native call inside post-commit work
contributes to both times. The final line gives Midge's engine-wide WAL and
ledger counts for the entire five-transaction window. The caller-thread and
engine counts have different denominators. Some maintenance calls sit outside
the named column, hash and time-series scopes.

The command saves raw JSON with per-exchange samples, cumulative worker
counters, source revision, executable hash and verified row/checkpoint counts.
To compare old and new runs without rerunning them, pass their files together.

```sh
python3 tools/projection_write_diagnose.py --report path/to/old.json path/to/new.json
```

Use the short observed run to find changes in work per event. For latency
qualification, turn observations off, run 200 warmups and 1,000 complete
transactions in each of three fresh processes, then repeat on the other
platform. Record all three p50s. The target is below 1 ms in every run.
The Tier 3 embedded replay control and Tier 5 mixed-reader workload answer
different questions. [Pgwire driver and controls](pgwire-projection-write-benchmark.md)

## What caused the December 2 baseline

One native Apple M5 with macOS 27.2.1, 24 GiB RAM and Rust 1.100.0 produced
the following measurements. Each cell lists three independent run medians.
The wire baseline began with an empty, unindexed projection, used one warm
connection and verified 1,200 rows and checkpoint 1,200 after each run.
The host had been quieted for these baseline runs. Start-of-run process
snapshots showed about 0.7–1.8 CPU cores in use across the host. The matched
policy experiment below had more variable starting load, about 1.0–4.6
cores. These snapshots describe load at launch only.

| Workload | p50 in ms |
| --- | --- |
| Pgwire, local disk, replayable | 100.993 / 94.753 / 93.959 |
| Pgwire, local disk, strict | 103.011 / 103.964 / 109.037 |
| Pgwire, Midge memory, replayable | 1.286 / 1.296 / 1.262 |
| Pgwire, ARM64 Docker server, local Docker volume, host client | 30.729 / 31.568 / 31.284 |
| Direct Midge 0.7.0, two keys in one local buffered commit | 0.114 / 0.112 / 0.112 |
| Direct Midge 0.7.0, same transaction with sync | 9.170 / 9.093 / 9.093 |

The primary pgwire transaction already used a buffered WAL commit for the
projection row and checkpoint. A separate native call-site trace found that
Cassie then requested five synchronous maintenance commits **per small table**.
They cleared column-batch debt, published the hash root, updated hash metadata,
cleared hash debt and cleared rollup debt. Both the projection and checkpoint
triggered this sequence. Above 512 projection rows the growing table marked
its aggregate hashes stale, eliminating one root publication per transaction.

A controlled native experiment kept every operation and the real local Midge
engine. It changed the policy only for synchronous calls inside collection
maintenance. Each pair used the same executable for both arms. The client
verified the rows and checkpoint and the driver inspected the resulting live
hash states. Each arm counted 15,560 native attempts and 9,312 requested
maintenance syncs over the 1,000 measured transactions.

| Pair | Original p50 / p95 (ms) | Buffered maintenance p50 / p95 (ms) |
| --- | ---: | ---: |
| 1 | 102.157 / 161.224 | 2.886 / 13.974 |
| 2 | 107.680 / 143.735 | 3.202 / 17.320 |
| 3 | 92.864 / 176.026 | 3.146 / 17.761 |

The intervention removed about 97% of median latency. It also weakened
maintenance durability. Production changes must retain the atomic row and
checkpoint, verified hashes, index freshness and repair on interruption. The
remaining 2.9–3.2 ms still exceeds the target. Source identities, individual
samples, CPU/RSS where recorded, operation traces and the experimental source
are in the [baseline evidence](evidence/projection-write-2026-12-02/baseline.tar.gz).

A second experiment left both tables' maintenance debt pending after the
real buffered commit. It verified the rows, checkpoint, individual row hashes,
pending repair debt and absence of a current root. The three uninstrumented
whole-transaction p50s were **1.050 / 1.021 / 1.059 ms**, with p95s of
**1.511 / 1.197 / 1.234 ms**. Each measured event used exactly one real native
commit. Readers needing a current derived hash would still require repair
in this experiment.

In a separate phase profile starting with 600 rows, 20 warmups and 100
measured events, this second experiment gave median client exchanges of
0.124 ms for BEGIN, 0.148 ms for SET LOCAL, 0.495 ms for INSERT, 0.501 ms for
the checkpoint UPDATE and 0.624 ms for COMMIT. The whole transaction took
2.151 ms median in this profile. The per-exchange medians have independent
distributions. Both prepared statements dispatch planning, description and
execution workers on this driver path.

In a third experiment, a volatile storage mock replaced Midge's transaction
work and retained Cassie's SQL and maintenance code. It used an ordered
in-memory map and real Midge in-memory family setup. Three full runs gave
**0.868 / 0.868 / 0.869 ms p50**, with **1.997 / 2.089 / 2.050 ms p95**.
Cassie still made 15,560 commits per 1,000 events. The mock passed checks
for final values, rollback and a reader holding a snapshot across a writer's
commit. The shim rejects concurrent range-conflict validation and models
only the transaction behavior used here. Its own map and lack of WAL make
the measured latency specific to this implementation. Subtracting it from
a real-engine run would misstate Midge's cost.
