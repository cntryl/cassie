# Projection write baseline on Apple M5

`baseline.tar.gz` contains 24,000 individual native pgwire, Docker pgwire,
direct Midge and controlled policy-comparison samples in `samples.jsonl`.
Three additional 1,000-sample runs with unfinished derived work and two
100-sample phase profiles are under `experiments/`. Durations are nanoseconds.
`environment.json` identifies the host, Docker VM and per-run data volume.
The quiet Docker runs used daemon 29.10.1. The earlier busy campaign used
daemon 29.9.3 before Docker Desktop restarted.
The host client and container have separate resource observations. Each named
run records its source identity. `sha256.json` covers the archive members.
Three additional 1,000-sample volatile mock reports and their sources are in
`mock/`. For the pgwire, policy, debt and mock runs, the environment file also
contains summed host-process CPU at launch, expressed as a percentage of one core.

The two `worker-reports/` files are short, instrumented observations taken on
a busy host. They can be passed directly to
`python3 scripts/projection-write-diagnose.py --report` to inspect the
structural counts. Their timings are sensitive to contention and observation.
`native-commit-traces.json` records native call sites, relation names, debt
types, requested and applied policies, durations and outcomes for the
separately traced local runs at initial row counts zero and 600.

## Reproducing the controls

- The uninstrumented pgwire driver was built at
  `61ba47389c6c95321289c28c05cb72083f168afd`. Run the `tier4_projection_write`
  target in the optimized bench profile with the study's storage and mode.
  Use a fresh process and store each time. For Docker, use the exact server
  image in `samples.jsonl` and a fresh local volume for each run.
- The two scratch patches independently apply to
  `6d308b1092200b3635d193c00e3b6dd803cfdd26`. In a disposable checkout,
  apply one patch, build the same bench with observation features off, and run
  its executable directly. Set `CASSIE_PROJECTION_BENCH_SOURCE` to the
  commit, patch and executable identities. Keep `CASSIE_SCRATCH_TRACE=off` for
  timed runs. With `counterfactual-v1.patch`, select
  `CASSIE_SCRATCH_POLICY=preserve` or `buffer_derived` on the **same binary**.
  With `counterfactual-debt-v2.patch`, select `leave_debt`. The first
  intervention weakens maintenance durability and the second leaves repair
  debt outstanding. The patches are exclusively for measurement.
- For the direct two-key Midge control, build the included `direct-midge/`
  Rust crate using `cargo build --locked --release`. Run with
  `MIDGE_DIRECT_PATH` set to a fresh directory, `MIDGE_DIRECT_SOURCE`
  set to the driver and executable identity, and `MIDGE_DIRECT_POLICY` set to
  `buffered` or `sync`. It verifies the final row and checkpoint on a clean
  reopen. The raw pgwire cases verify live reads.
- For the volatile transaction mock, put the included `mock/shim/` crate
  beside a disposable workspace at the pgwire driver commit above. Apply
  `mock/workspace.patch` to that workspace, then build and run its
  `tier4_projection_write` target with the `memory` fixture. The scratch
  receipts give the exact shim, driver and executable hashes. The shim
  delegates column-family setup to real in-memory Midge. Its transactional
  state lives only in process memory.

See the [pgwire driver configuration](../../pgwire-projection-write-benchmark.md)
and [latency and call-site interpretation](../../projection-write-diagnosis.md).
