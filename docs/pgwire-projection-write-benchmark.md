# Pgwire projection-write diagnostic

`tier4_projection_write` starts one fresh Cassie engine and a real TCP pgwire
listener in the benchmark process. Its default sample contains five sequential
client exchanges on a warm connection: BEGIN, SET LOCAL replayable, a prepared
parameterized insert, a prepared checkpoint update, and COMMIT. Setup and
verification are outside the timed boundary. Each successful transaction writes
one row and advances the checkpoint. The driver verifies their final values.

Build an optimized binary with `cargo bench --locked -p cassie-e2e --bench
tier4_projection_write --no-run`, then run that exact binary directly without
compilers or other measurement workloads active. Save stdout, stderr, process
exit code, `/usr/bin/time` CPU and maximum RSS, source/tree/executable hashes,
Rust profile and toolchain, host configuration, and storage configuration with
each fresh-process run. Set `CASSIE_PROJECTION_BENCH_SOURCE` to the exact source
and build identity. Defaults are 200 warmups and 1,000 measured samples; the
warmup/sample overrides are for explicitly labelled smoke runs only.

| Variable | Default | Other values |
| --- | --- | --- |
| `CASSIE_PROJECTION_BENCH_STORAGE` | `local` | `memory`, `cloud-simulated` |
| `CASSIE_PROJECTION_BENCH_MODE` | `replayable` | `strict` for historical remote servers or to verify rejection of the retired policy |
| `CASSIE_PROJECTION_BENCH_SHAPE` | `unindexed` | `indexed` |
| `CASSIE_PROJECTION_BENCH_SEED` | `0` | Nonnegative initial row count |
| `CASSIE_PROJECTION_BENCH_WORKLOAD` | `transaction` | `insert_transaction`, `autocommit`, `single_request`, `network` |
| `CASSIE_PROJECTION_BENCH_INSTRUMENT` | `no` | `yes` for separate exchange-timing runs |
| `CASSIE_PROJECTION_BENCH_WORKER_OBSERVATIONS` | `no` | `yes` for in-process feature-enabled attribution runs |
| `CASSIE_PROJECTION_BENCH_DELAY_US` | `0` | Delay on every forwarded proxy read |
| `CASSIE_PROJECTION_BENCH_REMOTE` | unset | Address of a fresh external pgwire server |
| `CASSIE_PROJECTION_BENCH_SERVER_SOURCE` | unset | Required exact server source/build for remote mode |
| `CASSIE_PROJECTION_BENCH_WARMUPS` | `200` | Positive smoke count |
| `CASSIE_PROJECTION_BENCH_SAMPLES` | `1000` | Positive smoke count |
| `CASSIE_PROJECTION_BENCH_FAILURE_PROBE_AFTER` | unset | Test failure reporting after this many measured successes; invalidates the run |

Run `local` and `cloud-simulated` to find a change that slows only cloud mode.
The simulated object store is a local directory, so the run needs no provider
and shows Cassie's cloud write path, not provider or upload latency. On
2026-12-26 both modes had a median of about 2.2 ms per transaction and 1.1 ms per
autocommit insert.

Use `insert_transaction` for the time a client waits from sending `BEGIN` until
it receives the `COMMIT` response. It sends three sequential requests on one
warm connection, with a prepared single-row `INSERT` between them. Use
`autocommit` to time just the prepared `INSERT` and its acknowledgement. Both
use the server's default write policy. Both verify the inserted rows and that
the checkpoint kept its original value. Set `CASSIE_PROJECTION_BENCH_REMOTE`
and `CASSIE_PROJECTION_BENCH_SERVER_SOURCE` to measure a separate server process.

The single-request lane uses literals in one simple-query message, so it includes a
different parse and parameter path. The network lane sends `SELECT 1`; its
proxy control sleeps per forwarded read, not per transaction or guaranteed
packet. Report actual topology, including whether a client is in the container or
crosses Docker Desktop's published-port forwarding. The remote server must be
fresh, use the benchmark root password `projection-benchmark`, and match the
reported storage mode; engine counters are unavailable remotely.

JSON contains all latency samples, median (the arithmetic mean of the middle
two samples for even counts), nearest-rank p95, throughput, start/end row counts,
and segments with final row count at or below 512 versus above 512. The full
sample grows the table and can mix maintenance regimes; neither segment proves
which physical code path ran. A `yes` instrumentation run records each client
exchange separately and must not be mixed with uninstrumented performance
samples. With `--features replay-benchmark-observation` in a separate instrumented
build, native WAL and ledger sync snapshots bracket measured transactions and
are engine-wide: they include background activity and do not identify commits
or physical syncs on the request thread. Use matched embedded
`tier3_replay_durability` observation runs for caller-thread native commit
sources, reported separately. Its `primary_attempts` means all unscoped native
commits, not exclusively the primary row/checkpoint commit. Runtime pgwire
metrics report cumulative boundary durations and include background activity;
they do not resolve all planning, execution, and maintenance work per request. An operation or verification error emits an invalid record with completed samples
and the failure details, then terminates nonzero; retain that record, stderr, and
the exit status rather than treating missing results as successful samples.

This serial driver does not by itself establish concurrent-client throughput,
restart recovery, exact per-request syncs, or Docker host-forwarding overhead.

Worker-observation runs copy and serialize only the process-wide pgwire worker
totals at the six boundaries around the five exchanges. They require
`replay-benchmark-observation`, an in-process server, and the transaction workload.
Collect these separately from acceptance measurements because sampling adds work
between exchanges. Deltas can isolate exchange-associated work only when other
workers are quiet.
Operation totals include native and post-commit time; cleanup is separate.
Native durations are caller-thread direct commit time and do not count background
work or establish physical syncs. Workers lost to panic are counted separately.

The optional `native_hash_stages` map groups native calls by fixed hash
publication stage. Missing stages have zero totals. Each stage reports
attempts, successes, failures, unknown outcomes, and caller-thread commit
time. Outcomes describe the native call before Cassie handles its result.
Direct rebuilds can carry hash stages while the existing aggregate source
counter counts them as primary. Successful staging contributes counts and
encoded key/value byte totals for point puts and deletes in those attempts,
including a staged terminal debt
delete. These count mutation calls before native admission, which can include
repeated keys. Reads, point assertions, native framing, and unstaged or aborted
adapter work are outside that byte accounting.

The two nonblocking local WAL frontier reads bracket each tagged native call.
`local_frontier_advanced_attempts` and `local_frontier_advanced_elapsed_ns` are
the subset where the published local durable sequence rose. Subtract those
from stage totals for the other subset. `commit_sequence_ahead_attempts` counts
successes whose returned sequence was ahead of the post-call committed
sequence snapshot. Frontier movement can include concurrent work and
publication can lag actual I/O. Use engine-wide WAL append, encode, write
syscall and fsync durations and sync counts from the surrounding window for
separate corroboration.
