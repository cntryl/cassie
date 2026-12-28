# Relational scale and skew fixture

`tools.relational_scale_skew` defines the frozen 21 cases at each of 10,000,
100,000 and 250,000 rows. It supplies streaming input, matched statements and
exact ordered answers for local qualification. The registered Tier 5 controls
and the fixed dashboard keep their existing fixtures. [#1751 fixture scope](https://github.com/cntryl/cassie/issues/1751#issuecomment-8131336634) · [#1389 dashboard](https://github.com/cntryl/cassie/issues/1389)

| Cases per scale | Input and query | Comparison |
| --- | --- | --- |
| 9 indexed pages | 1%, 10% and 50% selectivity crossed with page limits 20, 100 and 500. Both engines declare the `(score, id)` index and order the result by `score`, then `id`. | Pinned PostgreSQL 19.0 |
| 9 grouped reports | The same selectivities crossed with label domains of 4, 64 and 512. Both engines return the count and sum of `amount` for each observed label in label order. Cassie declares the table as columnar. | DuckDB |
| 3 one-to-many joins | A hot owner matches 1, 16 or 64 orders. Each table has the same row count at a given scale for all three fanouts. Both engines return up to 50 order IDs, owner names and amounts in order-ID order. | DuckDB |

Use the pinned PostgreSQL image for new indexed comparisons. The earlier issue
receipts retain PostgreSQL 18.6 and DuckDB 2.0.1 as their recorded versions.
[PostgreSQL image and version pin](parity/docker.py)

Ordinals start at zero. IDs use six decimal digits, score is `ordinal % 1000`,
and amount is the ordinal. A strict score upper bound of 10, 100 or 500 selects
the documented percentage at each scale. Group labels use three decimal digits
from `(ordinal * 73 + ordinal // 1000) % group_count`. The hot owner's key is
zero. The first `fanout` order ordinals reference that key and each remaining
order references its own successive owner key, starting at one. Owner names
are `owner-` followed by the six-digit owner key.

From the repository root, import the fixture for a local driver or loader.

```python
from tools.relational_scale_skew import CASES, SCALES

fixture = CASES[0].fixture(SCALES[0])
for table in fixture.tables:
    cassie_ddl = table.ddl("cassie")
    comparison_ddl = table.ddl(fixture.comparison)
    cassie_rows = table.rows()
    comparison_rows = table.rows()
```

Create and load the tables in a fresh namespace or clear the fixture tables
between differing inputs. Each `rows()` call starts a fresh iterator in column
declaration order. Execute `fixture.query(engine)` with the same
`fixture.parameters` and materialize the full result in each arm. The statement
uses psycopg parameter markers for Cassie and PostgreSQL and DuckDB markers for
DuckDB. Compare both ordered results to `fixture.expected`. The page oracle
visits the qualifying score strides directly. The group oracle visits those
strides and accumulates only observed labels. The join oracle derives the
capped hot page directly. Report the rows checked in each arm and the actual
returned row or group count. Record whether any failure occurred during setup
or during query execution.

The fixture supplies inputs and expectations. Matched load, query admission,
actual access paths and counters, and timings are separate qualification work.
The fixture regression command is `python -m unittest tools.test_relational_scale_skew`.

## Indexed correctness driver

Run from a clean checkout with the parity client's Python dependencies and Docker
available. The default builds Cassie from the current commit and checks all
27 indexed cases. An existing Cassie image can be selected explicitly.

```sh
python -m tools.relational_scale_skew_indexed --scale 100000
python -m tools.relational_scale_skew_indexed --output target/scale-skew-indexed.json
```

The driver reuses the parity server controls and pinned PostgreSQL 19.0 image.
Each server gets 2 CPUs and 4 GiB. Cassie uses a fresh local volume, a 256 MiB
statement memory limit, a 30-second statement timeout, and a disabled result
cache. PostgreSQL uses a fresh volume, the C locale, and a 30-second statement
timeout. Each scale has its own schema. Both arms maintain the composite
index during identical streaming loads in batches of at most 250 rows.
PostgreSQL collects statistics after loading.

The JSON report keeps source and image identities, selected scales, setup
phase failures with the amount loaded, and a result for each query and arm.
It retains the oracle, full ordered answer and first difference, and the raw
`EXPLAIN ANALYZE` text or failure. The command succeeds when every selected arm
matches the oracle and returns an execution plan. Setup, query and plan
errors remain separate. The driver supplies indexed correctness and execution
path evidence. The fixed dashboard, DuckDB reports and fanouts, and timed
comparisons have separate qualification.

## Analytical correctness driver

Install the optional `duckdb` Python package alongside the parity dependencies.
The driver reports its installed version and configured thread and memory limits.
Each distinct group domain or fanout uses a fresh in-memory DuckDB database
and an independent namespace in the same Cassie container. The three
selectivities reuse a loaded input at the same scale and group domain.

```sh
python -m tools.relational_scale_skew_analytical --scale 10000
```

The default selects all 36 analytical cases and writes
`target/scale-skew-analytical.json`. The report keeps the complete ordered
answers and independent expectations and separates setup, answer and plan
outcomes. Cassie's container limits are reused from the indexed driver.
DuckDB runs in the driver process with its own configured memory and thread
limits. This is a correctness and plan check. A matched analytical timing or
the independent dashboard control requires separate qualification.

## Shared ordered-read control

Run `python -m tools.ordered_read_qualification --cassie-image IMAGE` for
the fixed #1389 fixture and the #1859, #1860 and #1861 probes. The full
campaign uses three fresh paired trials, five warmups and 100 checked
samples per trial. Use `--quick` for a smoke run. The driver retains raw
samples, p50 and p95, and subsequent EXPLAIN ANALYZE output including the
page plans after dropping the feed index. Checkpoint timing begins after
the writer returns from COMMIT and includes all result rows. Pre-commit
and missing-key checks use the other connection. The report describes
the selected profiles and results without deciding the backlog issues.

## Optional checked timing

Correctness-only remains the default. Pass `--samples` greater than zero
to time repeat queries against the same loaded relations. For example:

```sh
python -m tools.relational_scale_skew_indexed --scale 100000 --warmups 5 --samples 100
python -m tools.relational_scale_skew_analytical --scale 100000 --warmups 5 --samples 100
```

Each arm first checks the rows and records its actual `EXPLAIN ANALYZE` plan.
Samples time only a serial SELECT and its complete fetch. Warmups and sample
results are checked against the independent ordered oracle outside the timed
interval. Load, plan capture and comparisons between returned rows are outside
the intervals. The report keeps raw successful durations in nanoseconds,
separate warmup or sample failures, and nearest-rank p50, p95 and p99. Serial
queries per second is the successful sample count divided by the sum of its
fetch-inclusive intervals. It is absent when any sample or warmup fails and
does not measure concurrent capacity.

The reports identify each workload case and engine, image and host, profile,
and the actual execution boundary. Cassie and PostgreSQL use separately
limited containers. Indexed timing records both image architectures and
rejects mismatches before starting either server. The legacy analytical mode
runs DuckDB in the host process with its configured memory and thread limits.
Cassie runs in a container. These runs do not measure native pressure or worker, candidate
and memory counters beyond any information available in the retained plans.
Independent dashboard controls and native pressure are separate evidence.

## Analytical timing with matched container limits

The optional DuckDB container arm keeps the same 36 analytical cases and uses
a second container with the same CPU, RAM, and swap caps as Cassie. The
host needs Docker and the parity Python dependencies. Prepare a Linux image
with Python 3.12, the parity Python dependencies, and DuckDB 1.4.4 installed
from a pinned wheel for the Cassie image architecture. Pass a digest or local
image ID, together with the published Cassie image that reports
`statement_peak_accounted_memory_bytes`.

```sh
python -m tools.relational_scale_skew_analytical \
  --cassie-image "$cassie_image" --duckdb-image "$duckdb_image" \
  --scale 10000 --scale 100000 --scale 250000 \
  --warmups 5 --samples 100 \
  --output target/assembly-line/1751-analytical-final.json
```

The DuckDB worker uses its embedded Python connection in the limited
container, while the Cassie arm includes the pgwire connection. The receipt
records these execution boundaries, the worker's resolved image, version,
reported settings, and effective container caps. Legacy runs without
`--duckdb-image` retain their host-process comparison and output.

Both arms retain the checked rows, raw plans, and timing samples. The
container mode also keeps Cassie's statement-scoped EXPLAIN work and peak
request-accounted memory and marks aggregation and column-vector worker
counters as runtime-window observations. After timing, a separate checked
DuckDB SELECT retains the raw JSON profile, including rows scanned and
buffer-manager peak. DuckDB's configured threads and buffer peak describe
different quantities from observed workers and Cassie's request-accounted
memory. The receipt preserves unavailable fields as null and keeps diagnostic
failures separate from successful samples. Timing excludes profile capture,
oracle validation, and communication with the DuckDB worker.

### Indexed work replay

Add `--runtime-evidence` to the indexed driver to make one additional
serial, fully fetched Cassie SELECT per case after the normal answers,
plans, and any timing samples at all selected scales. The disposable
server publishes its administrative REST port only on host loopback.
The driver opens an authenticated session via the existing login route
and sends its session cookie only to that process's metrics endpoint.
The Docker container and its volume are removed at completion.

```sh
python -m tools.relational_scale_skew_indexed \
  --cassie-image "$cassie_image" --runtime-evidence \
  --output target/scale-skew-indexed-work.json
```

Each replay reuses the loaded fixture and independently checks every
returned row. It requires one range-scan increment, the exact collection
and composite index identity, and a positive decoded-hit count matching
the expected page size. Collection scans and named heap-candidate reads
must stay unchanged, as must their row counters when reported. Logical data
reads require a comparable delta, including zero. The receipt keeps raw
selected snapshots and deltas, with null for optional counters that cannot
be compared. Those are isolated
runtime-window observations, including logical data read counters and
parallel workers. Decoded index hits are separate from heap candidates
and physical I/O. Failed evidence remains separate from retained answer
and timing receipts.
