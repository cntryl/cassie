# PostgreSQL parity

One command decides parity. It compares a Docker-hosted Cassie, built from the
checked-out commit, with Docker-hosted PostgreSQL 18.6 pinned by image digest.
Both servers get the same CPU and memory limits, fresh volumes and durable
local storage, and both are reached over pgwire. In-process benchmarks find
costs; they never decide parity.

```sh
python3.12 -m venv target/parity-venv
target/parity-venv/bin/pip install -r tools/parity/requirements.txt
target/parity-venv/bin/python -m tools.parity            # full run: the ship bar
target/parity-venv/bin/python -m tools.parity --quick    # one profile, one trial: for iterating
```

The run builds `cassie-parity:<HEAD>` from a clean checkout; pass
`--cassie-image` to reuse an image. A fresh build compiles Cassie twice
to apply profile-guided optimization, which can take 20 minutes or more. The
training SQL shares no tables or queries with this comparison. The run needs
Python 3.12 and a Docker daemon with CPU, memory and swap limits and room for
two 2-CPU, 4-GiB servers. Use an idle machine for a full run. The report goes to `target/parity/report.json`, and
the exit code is 0 only when everything passes.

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

## 2. Performance

The 14 workload queries run on one baseline profile: 2 vCPU with 4 GiB for each
server, and a 256 MiB query budget for Cassie. The run uses 3 trials on fresh
server pairs, and the second trial reverses start and load order. Each query
gets 5 checked warmups, then 100 alternating request pairs, and every response
is checked.

A query passes when Cassie matches or beats PostgreSQL at both p50 and
nearest-rank p95, pooled over all trials and within at least two of the trials.
**Parity means every query passes.** There is no noise allowance. A `--quick`
run uses 1 trial and 20 pairs, and never counts as parity.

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
