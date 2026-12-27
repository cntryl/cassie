# Deployment Profiles

These named profiles define how Cassie benchmark and readiness evidence is collected. A
profile is a reproducible comparison boundary, not an SLA. Local fallback-storage runs are
diagnostic and must not be recorded as disk-backed deployment evidence.

## Cloud-backed runtime configuration

Cloud deployments set `CASSIE_STORAGE_MODE=cloud`, choose one of the documented
`CASSIE_STORAGE_PROVIDER` values, and provide that provider's required bucket or
container, region, endpoint, and credentials. The default
`CASSIE_STORAGE_CLOUD_DURABILITY=background` acknowledges local visibility and
uploads asynchronously. Cassie rejects the retired `strict` setting at startup.
A cloud commit does not wait for its upload. In containers with 4 CPUs, one
client and a local emulator, cloud mode was not slower than local mode on
2026-12-26: 0.34 ms against 0.37 ms for a read by key, 3.3 ms against 8.1 ms for a
one-row update of a 500-row table, and 1.7 ms against 5.6 ms for an insert. On a
macOS host the order was reversed for writes, because a single commit took
0.3 ms in cloud mode and 0.1 ms in local mode there and a statement makes several
commits. `tier4_projection_write` covers local and simulated cloud storage
([#2071](https://github.com/cntryl/cassie/issues/2071)).
The complete provider matrix and
credential sources are in [Environment Variables](environment-variables.md).

## `workstation-apple-m5-arm64-apfs`

- Host: Apple M5, arm64, macOS, APFS.
- Storage: disk-backed `CASSIE_STORAGE_PATH` on the local APFS volume.
- Runtime: repository defaults unless a benchmark owner declares an override in the artifact.
- Fixtures: Tier 1-4 declared workload fixtures plus Tier 5 scale axes and the Tier 6 endurance scenarios.
- Workload: mixed SQL reads/writes, retrieval, projections, transport, restart, and recovery-sensitive paths.
- Toolchain: exact `rust-toolchain`/Cargo lock state recorded with the artifact.
- Status: existing local evidence profile; not representative native-Linux production evidence.

## `native-linux-amd64-disk`

- Host: Linux amd64, with the CPU, memory, kernel, filesystem, and mounted-volume identity recorded.
- Storage: disk-backed `CASSIE_STORAGE_PATH` on the declared native filesystem; fallback storage is not valid.
- Runtime: repository defaults plus explicitly recorded profile overrides for admission, memory, workers, and timeouts.
- Fixtures: the same Tier 1-6 owner and scale contract as the Apple profile wherever the owner applies.
- Workload: the same named mixed workload and client/worker axes, preserving fixture and query-shape identity.
- Toolchain: exact Rust toolchain, lockfile, Cassie commit, Midge revision, and benchmark run ID recorded.
- Status: required representative-Linux profile; evidence remains pending until a complete retained run exists.

## `native-linux-arm64-disk`

- Host: Linux arm64, with the CPU, memory, kernel, filesystem, and mounted-volume identity recorded.
- Storage: disk-backed `CASSIE_STORAGE_PATH` on the declared native filesystem; fallback storage is not valid.
- Runtime, fixtures, workload, and toolchain: the same contract as `native-linux-amd64-disk`, executed natively rather than through emulation.
- Status: required release-architecture rehearsal profile; evidence remains pending until a retained operational and benchmark bundle exists.

## Process memory

The query and storage budgets bound the memory that Cassie accounts for. The process needs more:
the allocator, caches, connections and the native buffers of the storage engine are outside of
them. These figures were measured on 2026-12-26 in a Linux container over cloud storage, for the
retry storm of issue #1652. They describe one host and are no guarantee.

| Work | Anonymous memory | Highest use of the container |
|---|---|---|
| 8 rounds of 4,080 commits from 680 clients, default storage budget (192 MiB) | 149 to 219 MiB per round, 191 MiB at rest | 359 MiB |
| The same with a storage budget of 64 MiB | 148 to 186 MiB, 174 MiB at rest | 312 MiB |
| One `string_agg` with a result of 11 MB | 296 MiB, then 211 MiB | 400 MiB |

- Memory levels off after the first rounds and does not grow with the number of commits. No commit
  failed and the container was not stopped for memory.
- Give the process at least 512 MiB with the default budgets. A smaller storage budget lowers the
  use only a little.
- A statement that needs more than `CASSIE_QUERY_MEMORY_BUDGET_BYTES` is refused with `54000` or
  `53200`; a sort of 400,000 rows over a budget of 64 MiB was refused without growth. A single
  large value is copied into the answer, so its statement can use several times its size.
- During a burst of new connections, those over the limit of pending handshakes are closed. Clients
  have to retry with a delay.
- `/metrics` reports accounted memory. Watch the memory of the container for the whole process.

## Diagnostic smoke profiles

`local-dev-fallback-2k`, `local-dev-fallback-10k`, `local-dev-fallback-100k`, and
`local-dev-fallback-250k` are the registered diagnostic fixture profiles. They use the configured
fallback only when tests explicitly opt in, and their artifacts must be marked `diagnostic` rather
than `complete`. The 2k profile owns subsystem-scale feedback; 10k and 100k cover fast and heavier
local evidence; 250k is reserved for manual Tier 5 curves. None can replace a disk-backed profile
or establish production thresholds.

## Artifact and ownership contract

Each retained artifact is named
`<profile>/<commit>/<run-id>/<owner>/<scenario>.json` and records the profile, host and
filesystem, Cassie/Midge revisions, toolchain, command, fixture identity, runtime overrides,
result rows, p50/p95/p99, throughput, fallback reasons, storage reads/writes, candidates, peak
accounted memory, workers, and cancellation latency where applicable.

The manifest's host context is mandatory: CPU model, online core count, total memory, filesystem
type, and total and available bytes for the evidence volume. These fields make repeated runs
comparable and diagnose capacity drift; a single host snapshot does not establish an SLA or a
production threshold.

Operational manifests use `cassie-operational-evidence.v2` for threshold proposals. They retain
the full `rustc --version --verbose` output and Cargo version, plus a normalized allowlist of
nonsecret runtime settings (storage mode and path kind, REST transport, query timeout, embeddings
provider, benchmark profile, and soak duration). The compiler host must match the declared native
Linux platform.

The recorded toolchain is the runner's, which is the compiler for the `cargo test` and `cargo
bench` evidence the workflow builds on the host. It is not the compiler that built the container
image: that image is identified by `image_digest` and `image_revision` instead. Two samples whose
toolchain differs are therefore not comparable for host-built evidence even when the image digest
matches, and a rebuilt image is detected through its digest rather than through this field.

`soak_duration_seconds` records how long the soak owners actually ran. A shape-only run skips them
and records `0`; a full run records the measured elapsed seconds, so a retained manifest cannot
claim a soak that never executed. The configured root password is never included.
V1 manifests remain historical diagnostic evidence and cannot enter a threshold bundle.

The benchmark owner validates schema and completeness; the release-readiness owner compares
only artifacts with matching profile, fixture, toolchain, and commit contracts. Retain the
latest complete manifest plus the prior complete manifest for comparison, and retain diagnostic
artifacts separately. Any missing axis, filtered owner, mixed commit, or smoke artifact keeps the
profile evidence incomplete.
