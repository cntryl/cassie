# Benchmark navigation

The [performance contracts](performance-contracts.md) own benchmark scope and
acceptance rules. The [local replay driver](../benches/tier3_replay_durability.md)
records write/clean-reopen diagnostics; the separately selected
[projection replay profiles](projection-replay-profiles.md) define the finite
read campaign, source-copy ownership, execution-path attestation and operator
interpretation. Diagnostic profiles and counters are not durability receipts.

## Running registered benchmarks

`tools/benchmark_workflows.py` reads the shared `cassie-bench` registry and
runs one owner with the same command locally and in Actions. Use a Linux arm64
host for comparable native-disk evidence. The command preserves local Cargo
and benchmark environment overrides.

```sh
# List registered timed owners in a tier.
python3 tools/benchmark_workflows.py list --tiers 3

# Run an owner directly with Cargo.
cargo bench --locked -p cassie-sql --bench tier2_subsystem_parser

# Run one owner in its release profile, writing cntryl-stress output below target/stress.
python3 tools/benchmark_workflows.py run tier3_system_query --profile full

# Run a deterministic, diagnostic smoke profile.
python3 tools/benchmark_workflows.py run tier3_system_query --profile smoke
```

The engine's `perf.sql.parameter_type_admission.128` scenario measures type
admission during binding, while the historical `perf.sql.parameter_binding.128`
measured wire value decoding, now covered by `bind_parameter_decode` in the
server's `tier2_subsystem_protocol_handlers` benchmark.

GitHub Actions uses `ubuntu-24.04-arm` and the repository-pinned Rust 1.100.0.
The pull-request build workflow checks the shared benchmark registry and
compiles every workspace benchmark target in the optimized profile. It does
not run measurements. Smoke profiles are available from measurement workflows
for diagnostic runs.

| Workflow | Profiles | Trigger |
| --- | --- | --- |
| **Benchmark: Build targets** (`benchmark-build.yml`) | — | Pull request |
| **Benchmark: Tiers 1–3** (`benchmark-tiers-1-3.yml`) | `smoke`, `standard`, `full` | Manual or daily |
| **Benchmark: Integration** (`benchmark-integration.yml`) | `smoke`, `standard`, `full` | Manual or weekly |
| **Benchmark: Endurance** (`benchmark-endurance.yml`) | `smoke`, `standard`, `full` | Manual or weekly |
| **Benchmark: Soak** (`benchmark-soak.yml`) | `smoke`, `full` | Manual or monthly |
| **Benchmark: Product** (`benchmark-product.yml`) | `smoke`, `full` | Manual |

Scheduled Tiers 1–3, Integration, and Endurance runs use `standard`. Scheduled Soak uses
`full`. Manual Tier dispatches can select one
tier or all three. Integration runs end-to-end transport and system scenarios.
Endurance runs larger sustained-pressure workloads. Soak runs mixed, transport,
and indexed-recovery workloads for one hour of measurement in `full`, within
a six-hour job limit. Smoke results are diagnostic. Each timed owner gets its
own job and report. The five non-vector product owners each run in a separate
job and upload an owner-named artifact retained for 90 days. At most two owner
jobs run concurrently, and a failure does not cancel the others.

Benchmark target names are unchanged. Timed artifacts retain their owner
identities; the five non-vector product artifacts include their owner in the
artifact name. The
internal registry tiers 4, 5, and 6 map to Integration, Endurance, and Soak,
respectively.

The registry classifies `relevance_cranfield`, `tier3_replay_durability`, and
`tier4_pgwire_fixture_profile` as diagnostics. The build workflow compiles
those targets and the measurement workflows leave them for direct Cargo runs.

The product workflow is manually dispatched from `main` on the same Linux
arm64 runner. A vector run selects one of
`exact`, `hnsw-1`, `hnsw-2`, `ivfflat-1`, or `ivfflat-2` and one half-open
query-ID range such as `0..250`; repeat the dispatch for other ranges and
configurations. Full vector runs require the private
`CASSIE_BENCH_VECTOR_INPUT_URL` HTTPS archive and verify pinned input hashes in
the benchmark owner. Corpus inputs and the downloaded archive are never
uploaded as workflow artifacts. Missing
private input blocks hosted full vector measurement without affecting other
product or timed runs.
