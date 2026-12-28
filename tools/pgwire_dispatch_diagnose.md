# Pgwire dispatch diagnostic

This diagnostic supports [worker rewaits (#1874)](https://github.com/cntryl/cassie/issues/1874)
and [fixed request cost (#2096)](https://github.com/cntryl/cassie/issues/2096).
It sends identical `SELECT 1` SQL with text results through libpq's simple
`exec_` and extended `exec_params` entry points. Each response must contain
exactly one row with `1`, and the server's frontend message counters must
match the intended protocol and request count.

Use the same dedicated Linux Cassie process and PID namespace for every arm.
Build Cassie with `replay-benchmark-observation`, select fixed memory and
worker limits, and leave unrelated traffic and background workloads off. Run
the diagnostic with a parity Python environment containing Psycopg. Set
`CASSIE_DISPATCH_DSN` to the server's connection string and
`CASSIE_DISPATCH_METRICS_TOKEN` to the raw value of an existing administrative
`cassie_session` REST cookie from Cassie login. Supply only the token
through the environment. The driver requires HTTPS
or a literal loopback HTTP address and disables proxies and redirects
for metrics requests. The revision, PID, connection and metrics endpoint
must refer to the same server.

```sh
python -m tools.pgwire_dispatch_diagnose \
  --pid "$cassie_pid" --revision "$cassie_revision" \
  --metrics-url http://127.0.0.1:8080/metrics \
  --output target/dispatch-serial.jsonl
```

The defaults alternate simple/extended and extended/simple order across four
pairs. Repeat with `--protocols simple simple` and with
`--protocols extended extended` for same-build noise. Record server CPU limits,
`CASSIE_MAX_QUERY_WORKERS`, shared and per-query memory, and the exact binary.
For a contention diagnostic, repeat with `--clients 16` and one server query
worker. The client requests are closed loop after per-arm warmup. Output is
one JSON object per completed arm with raw per-client latency samples and
elapsed time. A failed arm records its pair, ordinal, protocol, stage, and
sanitized error category. Observation validation reports fixed categories
for changed thread identity, counter regression, and frontend message
mismatch. The receipt omits exception details. The monotonic measurement start time is included
once execution starts. Earlier results remain available in the same file,
and the driver exits on the first failed arm. Use a fresh output file for
each run.

Runtime counters and OS counters cover different boundaries. A single idle
simple `SELECT` or `WITH` with a recognized ASCII keyword can reach
`pgwire_simple_query` directly when storage is healthy and a clean schema
cleanup check covers the current commit generation. Otherwise the request
can also start `pgwire_copy_parse`. Compare the worker labels per arm, since
an intervening commit can require another cleanup check. Extended traffic can use
`pgwire_parse_wait` or `pgwire_parse_snapshot` for parse admission,
`pgwire_bind_plan` for authoritative bind planning,
`pgwire_describe` for applicable descriptor work, and
`pgwire_extended_query` for Execute. The observed worker-label deltas
show which of these ran in the tested cycle. The separate
`blocking_worker_elapsed_ns` object retains the raw before and after snapshots
and the delta for dispatch-to-start, operation, and cleanup elapsed nanoseconds
per label. These are cumulative server counter deltas across the same REST
snapshot window as the worker counts. A label first reported after measurement
has a zero baseline. An unavailable counter on an existing label has a null
delta. An observed no-change counter has a zero delta. These totals are
distinct from per-request latency and do not identify individual context
switches.

Query-worker admission counts
a rewait when a queued statement wakes, fails to acquire a worker again
and goes back to waiting. Its first unsuccessful attempt is excluded.
Terminal admission counters exclude requests dropped before an outcome,
including outer shutdown cancellation.

Actual voluntary and involuntary context switches are summed from Linux
`/proc/PID/task/TID/status` for the whole Cassie process. The diagnostic
compares thread IDs and start times at both snapshots and rejects observed
thread churn or counter rollback. It cannot see a thread created and
destroyed inside the interval. Process counters include server background
activity and do not attribute individual switches to worker labels. REST
snapshots are taken outside the OS switch and latency windows. A process-wide
count plus worker boundaries is diagnostic evidence. Phase attribution of
actual switches, mixed long/short workloads, cancellation and timeout controls,
and any candidate improvement require separate qualification.
