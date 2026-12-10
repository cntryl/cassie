# Benchmark navigation

The [performance contracts](performance-contracts.md) own benchmark scope and
acceptance rules. The [local replay driver](../benches/tier3_replay_durability.md)
records write/clean-reopen diagnostics; the separately selected
[projection replay profiles](projection-replay-profiles.md) define the finite
read campaign, source-copy ownership, execution-path attestation and operator
interpretation. Diagnostic profiles and counters are not durability receipts.

To localize a slow projector write, run `python3 scripts/projection-write-diagnose.py`.
It reports the five pgwire exchanges and native commit counts from the same
transaction. [Short diagnostic and measured baseline](projection-write-diagnosis.md)

## Running registered benchmarks

`tools/benchmark_workflows.py` reads the shared `cassie-bench` registry and
runs one owner with the same command locally and in Actions. Use a Linux arm64
host for comparable native-disk evidence. The launcher preserves the selected
sample profile, run identity, and host metadata. `tier5_scaling_graph` selects
its registered `local-dev-graph-topology-memory-64m` deployment profile.
Other owners retain their configured deployment profiles.

```sh
# List registered timed owners in a tier.
python3 tools/benchmark_workflows.py list --tiers 3

# Run an owner directly with Cargo.
cargo bench --locked -p cassie-sql --bench tier2_subsystem_parser

# Run one owner in its release profile, writing cntryl-stress output below target/stress.
python3 tools/benchmark_workflows.py run tier3_system_query --profile full

# Run a deterministic, diagnostic smoke profile.
python3 tools/benchmark_workflows.py run tier3_system_query --profile smoke

# Verify the timed owner inventory against the complete-suite manifest.
cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- check
```

The [mixed time-series workload](time-series-mixed-workload-qualification.md)
keeps its own qualification commands, oracle, and artifacts. The generic timed
launcher and complete-suite manifest use the same owner inventory.

The engine's `perf.sql.parameter_type_admission.128` scenario measures type
admission during binding, while the historical `perf.sql.parameter_binding.128`
measured wire value decoding, now covered by `bind_parameter_decode` in the
server's `tier2_subsystem_protocol_handlers` benchmark.

The [database schema setup diagnostic](../crates/cassie-e2e/benches/database_schema_setup.py)
uses Docker and `psql` to time CREATE DATABASE and schema setup through pgwire.
The schema contains 160 tables, four indexes, and three property graphs. Each
case gets a disposable memory-mode server. Empty churn and populated churn
verify every DROP, while the retained case leaves populated peers live for
comparison. The parallel cases run four and nine independent clients with
authentication admission sized for the workload. The diagnostic retries DROP
for up to 20 seconds when Cassie reports `55P03` during deferred schema cleanup.
The JSON lines include per-database timings, initial DROP refusals, retry
counts, and final errors. A failed case returns a nonzero exit status.

```sh
python3 crates/cassie-e2e/benches/database_schema_setup.py --image "$CASSIE_IMAGE"
```

GitHub Actions uses `ubuntu-24.04-arm` and the Rust 1.100.0 toolchain pinned in
`rust-toolchain.toml`. Bench Smoke (`bench-smoke.yml`) compiles workspace bench targets on relevant pull requests;
manual dispatch also runs registered timed and product smoke owners.

| Workflow | Profiles | Trigger |
| --- | --- | --- |
| **Bench Tiers 1–3** (`bench-tiers.yml`) | `smoke`, `standard`, `full` | Manual or daily |
| **Bench Integration** (`bench-integration.yml`) | `smoke`, `standard`, `full` | Manual or weekly |
| **Bench Endurance** (`bench-endurance.yml`) | `smoke`, `standard`, `full` | Manual or weekly |
| **Bench Soak** (`bench-soak.yml`) | `smoke`, `full` | Manual or monthly |
| **Bench Product** (`bench-product.yml`) | `smoke`, `full` | Manual from `main` |

The four timed workflows call the shared `bench-run.yml` runner, which checks the
registry, selects the owners for the requested tiers, and runs one owner per job.

Scheduled Tiers 1–3, Integration, and Endurance runs use `standard`. Scheduled Soak uses
`full`. Manual Tier dispatches can select one
tier or all three. Integration runs end-to-end transport and system scenarios.
Endurance runs larger sustained-pressure workloads. Soak runs mixed, transport,
and indexed-recovery workloads for one hour of measurement in `full`, within
a six-hour job limit. Smoke results are diagnostic. Each timed owner gets its
own job and report. Manual Bench Smoke runs each timed and product owner
once at the smoke profile.

Existing benchmark target names and artifact identities are preserved. The
internal registry tiers 4, 5, and 6 map to Integration, Endurance, and Soak,
respectively.

The registry classifies `relevance_cranfield`, `tier3_replay_durability`, and
`tier4_pgwire_fixture_profile` as diagnostics. The smoke workflow compiles
those targets and the measurement workflows leave them for direct Cargo runs.

The product workflow is manually dispatched from `main` on the same Linux
arm64 runner. It runs non-vector owners serially. A vector run selects one of
`exact`, `hnsw-1`, `hnsw-2`, `ivfflat-1`, or `ivfflat-2` and one half-open
query-ID range such as `0..250`; repeat the dispatch for other ranges and
configurations. Full vector runs require the private
`CASSIE_BENCH_VECTOR_INPUT_URL` HTTPS archive and verify pinned input hashes in
the benchmark owner. Corpus inputs and the downloaded archive are never
uploaded as workflow artifacts; only product results are retained. Missing
private input blocks hosted full vector measurement without affecting other
product or timed runs.
