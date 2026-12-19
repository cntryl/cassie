# PostgreSQL 19 performance baseline

On December 19, 2026, Cassie passed all 760 SQL and protocol checks and
returned the expected answers for all 14 workload queries. PostgreSQL
19.0 was faster at pooled p50 and p95 on every query. Cassie passed the
latency criterion on 0 of 14 queries.

The performance goal is **14 of 14 queries at or below PostgreSQL 19.0
at both p50 and p95**, pooled and in at least two of three trials.
Preserve all 760 SQL and protocol checks and all 14 workload answers.
Use this run as the starting point for [PR #1952](https://github.com/cntryl/cassie/pull/1952).

## Query matrix

Times in milliseconds are pooled over 300 measured requests per query per
server. The p95 uses nearest rank. Gaps are Cassie's additional latency
relative to PostgreSQL, calculated before rounding the displayed times.

| Workload | Query | PG19 p50 | Cassie p50 | PG19 p95 | Cassie p95 | p50 gap | p95 gap |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Sales | `regional_quarter_rollup` | 0.848 | 0.990 | 0.930 | 1.130 | +16.7% | +21.6% |
| Sales | `monthly_sales_trend` | 0.441 | 0.752 | 0.526 | 0.872 | +70.7% | +65.7% |
| Sales | `regional_category_sales` | 0.291 | 0.511 | 0.363 | 0.593 | +75.6% | +63.1% |
| Sales | `quarter_fact_scan` | 0.355 | 0.374 | 0.401 | 0.433 | +5.4% | +8.1% |
| RBAC | `effective_permissions` | 0.367 | 0.474 | 0.484 | 0.679 | +29.3% | +40.2% |
| RBAC | `permission_granted` | 0.342 | 0.347 | 0.399 | 0.411 | +1.4% | +3.1% |
| RBAC | `permission_ungranted` | 0.280 | 0.324 | 0.334 | 0.380 | +15.7% | +13.7% |
| RBAC | `user_without_membership` | 0.301 | 0.320 | 0.410 | 0.482 | +6.1% | +17.5% |
| RBAC | `users_with_permission` | 0.471 | 0.871 | 0.556 | 0.999 | +85.0% | +79.7% |
| Accounting | `profit_and_loss` | 0.350 | 0.513 | 0.435 | 0.620 | +46.6% | +42.4% |
| Accounting | `balance_sheet` | 0.572 | 0.790 | 0.638 | 0.858 | +38.0% | +34.4% |
| Accounting | `cash_flow` | 0.442 | 0.717 | 0.517 | 0.814 | +62.3% | +57.3% |
| Accounting | `unbalanced_journals` | 0.356 | 0.482 | 0.409 | 0.545 | +35.5% | +33.3% |
| Accounting | `large_posting_totals` | 0.238 | 0.318 | 0.283 | 0.390 | +33.7% | +37.6% |

[Comparison CSV](matrix.csv) · [Per-trial CSV](trials.csv) · [Raw report](report.json.gz)

## Run identity and conditions

| Item | Recorded value |
| --- | --- |
| Time | 2026-12-19 19:35:27–19:36:21 UTC |
| Cassie revision | `dae5f795a1846f1b2e0c68982f6ec547bf55d6c7` |
| Cassie image ID | `sha256:78d611519812c5edd1110671b7533f8670d7671998cf49841b6c72bb53afa972` |
| PostgreSQL version | 19.0 |
| PostgreSQL image | `postgres@sha256:f8f9045d6c44914ba11f543c384de341695e210d2af440c6b82a409de20a80c6` |
| Architecture | Linux arm64 containers on Apple M5 Pro, macOS and Docker Desktop |
| Server limits | 2 vCPU, 4 GiB memory and swap limit equal to the memory limit for each container |
| Storage and cache | Fresh durable local volumes, Cassie execution result cache disabled |
| Cassie query memory budget | 256 MiB |
| Sampling | 3 trials on fresh server pairs, 5 warmups and 100 alternating measured pairs per query per trial |
| Run exit status | 1 for the measured latency failures |

Each query was checked over pgwire during warmup and measurement. The run
recorded 4,200 request pairs and 8,400 measured executions. The Docker VM
was shared with ten other running containers at setup. The [recorded container
limits](container-limits.txt) include the correctness pair and the three timing
pairs.

## Reproduce the comparison

The run used the repository's parity command with a [patch to select and
verify PostgreSQL 19.0](postgresql-19.patch). The patch applies only to the
comparison harness in a disposable checkout. Build the Cassie image from the
clean revision before applying it. Run these commands from the repository root.

```sh
pg19_record_dir="$PWD/docs/evidence/postgresql-19-baseline-2026-12-19"
pg19_revision=dae5f795a1846f1b2e0c68982f6ec547bf55d6c7
pg19_checkout=$(mktemp -d)
git worktree add --detach "$pg19_checkout" "$pg19_revision"
cd "$pg19_checkout"
docker build --label "org.opencontainers.image.revision=$pg19_revision" \
  -t "cassie-parity:$pg19_revision" .
git apply --unidiff-zero "$pg19_record_dir/postgresql-19.patch"
python3.12 -m venv target/parity-venv
target/parity-venv/bin/python -m pip install -r tools/parity/requirements.txt
target/parity-venv/bin/python -m tools.parity --cassie-image "cassie-parity:$pg19_revision"
```
