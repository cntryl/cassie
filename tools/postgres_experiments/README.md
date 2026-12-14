# Compare Cassie with PostgreSQL

Start with a checked query, then run the full comparison on an idle machine. See [the workload backlog and acceptance criteria](https://github.com/cntryl/cassie/issues/1864). To find where Cassie spends its time, use the in-process benchmarks in [Benchmark navigation](../../docs/benchmarks.md); they never decide parity.

This is the release comparison for the [ship bar](https://github.com/cntryl/cassie/issues/1864): Cassie and PostgreSQL 18.6 each run in a Docker container with the same CPU and memory limits, are loaded with the same fixtures, and answer the same 14 queries over pgwire. In-process benchmarks find costs; only this comparison decides parity. Build the Cassie image from the checked-out commit to preserve its identity in reports.

## Fresh checkout

Use a Unix host with Python 3.12, Git and a local Docker daemon. The validated comparison platform is **Linux ARM64 containers**. Docker needs CPU, memory and swap controls, with room for two 2-CPU, 2-GiB servers plus overhead, or three for the short application comparison. Install the repository's pinned Rust toolchain for the optional embedded benchmarks. Run all commands from the repository root in the same shell.

```sh
git clone https://github.com/cntryl/cassie.git
cd cassie
python3.12 -m venv target/compare-venv
. target/compare-venv/bin/activate
python -m pip install -r tools/postgres_experiments/requirements.txt
python -m unittest discover -s tools/postgres_experiments/tests
out=$(mktemp -d target/compare.XXXXXX)
echo "$out"
```

Keep the checkout clean and use a fresh output directory for each campaign. The Python tests do not need running database servers.

## Fast embedded check

```sh
CASSIE_STORAGE_MODE=memory BENCH_APPLICATION_FILTER=sales/quarter_fact_scan \
  BENCH_APPLICATION_WARMUPS=2 BENCH_APPLICATION_SAMPLES=7 \
  cargo bench --locked -p cassie-e2e --bench tier3_application_queries > "$out/embedded.jsonl"
```

The benchmark embeds the committed seed 42 snapshot, `crates/cassie-e2e/benches/tier3_application_queries/fixtures.json`, and checks its hash. No Docker image is needed. If the `sales`, `rbac` or `accounting` workloads change, regenerate the snapshot and update `FIXTURE_SHA256` in the benchmark:

```sh
python3 -B -c "from dataclasses import asdict; import json, sys; from tools.postgres_experiments import sales, rbac, accounting; sys.stdout.write(json.dumps([asdict(m.build(1, 42)) for m in (sales, rbac, accounting)], sort_keys=True))" \
  > crates/cassie-e2e/benches/tier3_application_queries/fixtures.json
```

The filter is a case-sensitive substring of `workload/query`. Use `rbac/` for a workload or omit the variable for all 14 relational cases. Defaults are memory storage, `BENCH_APPLICATION_QUERY_MIB=256`, three warmups and 20 samples. Use `CASSIE_STORAGE_MODE=local` for disposable disk fixtures. Inspect `first_work`, `sample_work` and `samples_ns` in each query record. The wire runner below provides graph and columnar variants and optional plans.

## Build the ARM64 images

```sh
export DOCKER_DEFAULT_PLATFORM=linux/arm64
revision=$(git rev-parse HEAD)
image="cassie-experiment:$revision"
docker build --platform linux/arm64 --label "org.opencontainers.image.revision=$revision" -t "$image" .
pg=$(python -c 'from tools.postgres_experiments.qualification import POSTGRES; print(POSTGRES)')
docker pull --platform linux/arm64 "$pg"
docker image inspect --format '{{.Architecture}} {{.Id}}' "$pg"
test "$(docker image inspect --format '{{.Architecture}} {{.Id}}' "$pg")" = "arm64 ${pg#*@}"
test "$(docker image inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$image")" = "$revision"
```

**Stop if either check fails.** Strict scoring requires the inspected PostgreSQL 18.6 image ID to equal the pinned digest. Some Docker image stores expose a different ID. Keep the original pin and use the ordinary runner for exploratory work if the check fails. The Cassie tag and OCI label identify the full local Git commit. The strict runners resolve that commit and record its tree.

## Ordinary wire checks

On another native architecture use this setup instead of the ARM64 build block. Both images must have the same architecture. Keep these results separate from ARM64 qualification.

```sh
unset DOCKER_DEFAULT_PLATFORM
revision=$(git rev-parse HEAD)
image="cassie-experiment:$revision"
docker build --label "org.opencontainers.image.revision=$revision" -t "$image" .
pg=postgres:18.6
docker pull "$pg"
```

With either setup, run a short Sales comparison and the low-memory correctness matrix.

```sh
python -m tools.postgres_experiments --cassie-image "$image" --postgres-image "$pg" \
  --workload sales --storage local --cassie-query-memory-mib 256 \
  --warmups 5 --samples 20 --explain --output "$out/sales.json"
python -m tools.postgres_experiments --cassie-image "$image" --postgres-image "$pg" \
  --storage local --cpus 2 --memory-mib 2048 --cassie-query-memory-mib 64 \
  --seed 42 --scale 1 --workload sales --workload rbac --workload accounting \
  --verify-only --variants --output "$out/matrix.json"
```

The shared fixtures contain 12,000 sales lines, 1,500 users with overlapping permissions, and 2,148 double-entry postings. A Python oracle checks every result. The runner uses loopback pgwire, separate fresh volumes and disabled Cassie result caching. It creates indexes before loading, so inserts include index maintenance. PostgreSQL collects statistics after loading. Variants check Cassie's graph RBAC and columnar fact tables against the same answers. `--storage memory` changes durability and belongs in a separate experiment.

## Strict PostgreSQL comparison

Use the ARM64 setup. Finish builds before measuring and run one command at a time.

```sh
python -m tools.postgres_experiments.qualification postgres "$image" "$out/pg"
python -m tools.postgres_experiments.verdict "$out/pg" --reference --output "$out/parity.json"
```

The first command writes `pg-1.json` through `pg-3.json` on independent server pairs. Each trial uses fresh local volumes and a 256 MiB Cassie query budget. Five checked warmups include the initial verification. Each query then gets 100 alternating request pairs with complete fetching. Trial two reverses load order and starting order.

Read `parity` in the verdict. Every one of the 14 relational queries must match or beat PostgreSQL at both p50 and nearest-rank p95 in the pool of 300 samples per arm and in the same two or more individual trials. There is no noise allowance for this comparison.

## Fargate resource matrix

Run the strict comparison once for each deployed task size: 0.25 vCPU with 512 MiB, 1 vCPU with 2 GiB and 2 vCPU with 4 GiB. Profiles run one at a time. Each writes `pg-1.json` through `pg-3.json` and `parity.json` to its own folder. A failed profile is recorded in `matrix.json` and the next profile still runs.

```sh
python -m tools.postgres_experiments.matrix postgres "$image" "$out/matrix"
```

In a 512 MiB container Cassie caps its per-query budget at 64 MiB, so the smallest profile uses that budget. The other profiles keep 256 MiB. To run a single size, pass `--profile cpu1-mem2048`. Score it with `verdict` and the same `--cpus`, `--memory-mib` and `--query-memory-mib` values. The ship bar is `parity` true on every profile.

## Paired Cassie comparison

To compare engine revisions, build a baseline directly from this clone's history. The example uses an earlier `main` commit; substitute the revision you are comparing against. Keep the candidate image and Python harness unchanged. Run the baseline against itself first to calibrate variation.

```sh
base=$(git rev-parse 08d10b88d8fa327410092730f38b9824f9c5af4a)
baseline="cassie-experiment:$base"
git archive --format=tar "$base" | docker build --platform linux/arm64 \
  --label "org.opencontainers.image.revision=$base" -t "$baseline" -
python -m tools.postgres_experiments.qualification "$baseline" "$baseline" "$out/aa"
python -m tools.postgres_experiments.qualification "$baseline" "$image" "$out/ab"
python -m tools.postgres_experiments.verdict "$out/ab" --calibration "$out/aa" --output "$out/gains.json"
```

`repeatable_gain` requires faster p50 and p95 pooled and together in at least two trials. `investigate` flags a slowdown exceeding the largest corresponding symmetric A/A ratio in the pool or at least two trials. These flags concern Cassie revisions only. Keep all raw trial files.
