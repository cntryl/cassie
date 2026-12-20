# Tier 3 typed join position maps

The locked `tier3_application_queries` fixture includes six Sales and
Accounting queries with typed hash joins. The quarterly rollup assembles joined
columns for both calendar and region. Monthly sales and category sales
each have one typed join. The three accounting reports have two joins.
The remaining eight application queries are controls for other paths.

The source determines each match's physical position under the selected
input batch. Direct left gathers can retain one position owner for
compatible columns. An all-matched right side can retain one code owner
across its dictionaries. The dictionary retains the validity of its
entries. Left views with existing position composition and right sides
with unmatched rows use their existing constructors.

The scoped change reuses the charged owners of existing typed views.
The compiled vector kernel sequence and aggregate common subexpression
work have their own qualification.

[Typed view contract](../../typed-batch-contract.md) · [Aggregate reuse PR](https://github.com/cntryl/cassie/pull/1945)

## Dynamic baseline and objectives

Base `1f13f24b` was clean. The benchmark executable matched the prior
bounded fact release. Instrumented baseline `5f3a138a` adds a completed
typed join output receipt without changing the map construction. The
calling-thread observation records match lanes, retained position
owners and retained entries copied across output batches. Initial writes
to positions and intermediate composition scratch have separate
lifetimes from retained map copies. Sampling profilers can attribute
frames to the allocator, so the decision uses these work counts and
paired statement latency.

The monthly target is 12 retained map owners and zero copies into
retained maps across the same six output batches and 1,449 matched
lanes. Require at least five of six faster pairs, a p50 reduction
of at least 5% on a targeted workload and a reduction exceeding
twice the median absolute deviation. Check p95, keep the same
logical outputs and investigate meaningful regressions on controls.
Use embedded and loopback Cassie runs separately, with the exact
pinned SQL, rows, indexes and answers. Both builds include the prior
bounded fact optimization. The fixture uses seed 42, scale 1, memory
storage and a 256 MiB query budget. Its SHA-256 is
`449eb8635375e972eb5441dd6a00e48678f58e836d10a1ebb6f63c262b64c228`.

## Observed warm work

The result oracles, matched lanes, join output batch counts, scan
counters and result-cache policy agreed on all 14 queries. These
counters cover the existing join-output constructor. Each copied
entry is one position copied into a retained map. The count excludes
the initial writes into the two input position vectors and the
intermediate scratch used for composed views.

| Query | Join output batches | Owners before → after | Copied positions before → after | Peak bytes before → after |
| --- | ---: | ---: | ---: | ---: |
| Quarterly rollup | 94 | 564 → 329 | 35,928 → 8,982 | 134,765 → 134,765 |
| Monthly sales trend | 6 | 30 → 12 | 7,245 → 0 | 68,330 → 61,538 |
| Regional category sales | 1 | 7 → 2 | 2,436 → 0 | 115,388 → 101,188 |
| Profit and loss | 12 | 78 → 36 | 4,744 → 596 | 277,202 → 273,410 |
| Balance sheet | 16 | 110 → 60 | 25,784 → 6,448 | 389,246 → 376,622 |
| Cash flow | 16 | 117 → 60 | 12,321 → 2,900 | 237,575 → 230,631 |

Monthly and category sales reach zero retained-map copies. The
quarterly rollup and Accounting queries have two join stages. Their
later stages still compose left views where needed. Nonempty matched
right dictionaries keep their source validity.

[Observed work by query](work.csv)

## Paired whole-query latency

Both series alternate six fresh process pairs per client. Every process
checks the full 14-query workload. It records the first request, three
warmups and 20 measured requests per query with the result cache
disabled. The two binaries were built and run inside the same detached
checkout on the Apple M5 Pro. All 472 compiler target profiles, the lock,
fixture, SQL, and timing harness matched across builds. The figures
show median trial p50 and the median of paired p50 changes. The CSVs
include p95, pair counts, median absolute deviations and first
requests. First-request latency in the full workload can reuse state
from earlier queries. The loopback request follows the embedded call.

| Query | Embedded p50 before → after | Paired p50 | Embedded repeat | Loopback p50 | Loopback repeat |
| --- | ---: | ---: | ---: | ---: | ---: |
| Quarterly rollup | 533.000 → 508.990 µs | −5.66% | −5.13% | −3.43% | −3.50% |
| Monthly sales trend | 247.312 → 239.083 µs | −3.00% | −2.37% | −2.08% | −1.15% |
| Regional category sales | 174.614 → 172.531 µs | −1.56% | −2.09% | +1.90% | −0.79% |
| Profit and loss | 175.728 → 170.780 µs | −2.49% | −2.25% | +0.20% | −2.36% |
| Balance sheet | 367.333 → 349.750 µs | −5.40% | −5.89% | −3.40% | −3.94% |
| Cash flow | 330.740 → 321.822 µs | −2.70% | −2.67% | −1.82% | −3.35% |

The quarterly rollup and balance sheet clear the preregistered embedded
p50 rule in both rounds, with six faster pairs each. Paired embedded
p95 fell 7.68% and 6.27% for quarterly rollup and 5.23% and 6.41%
for balance sheet. Each of the four other targeted queries shows a
smaller embedded p50 reduction in both rounds.

[Embedded pairs](embedded.csv) · [Loopback pairs](loopback.csv) · [Embedded repeat](embedded-repeat.csv) · [Loopback repeat](loopback-repeat.csv)

Two untouched scan controls showed larger p95 readings in the second
full-order embedded series. Quarterly fact totals measured +27.58%
with a 20.66 percentage-point median absolute deviation. Large
posting totals measured +9.84% with a 14.65-point deviation. Six
isolated pairs per query, each with 100 measured samples after three
warmups, measured +0.19% p50 and −3.74% p95 for quarterly fact totals
and −1.97% p50 and −0.52% p95 for large posting totals. The full-order
CSV preserves the original observations. None of the unrelated
guard flags repeated on the matched controls.

[Isolated quarterly fact totals](isolated-quarter.csv) · [Isolated posting totals](isolated-postings.csv)

## Qualification

Candidate `a0cf822f` shares accounted map backing within each input
domain. Three focused regressions cover repeated and permuted input
selection, composed left columns with unmatched outer rows, and the
exact tracked memory limit with cleanup after a one-byte refusal.
Jev selected sharing for direct views with confidence 1.00. The review
checked its domain, allocation and diagnostic-count leads against the
source. Deterministic probes exercised 5,760 selection and nullability
cases and 38,220 allocation schedules. The test-first commit preceded
implementation, and its regressions first ran in the integrated gate.

Forty-six diagnostic statements per build cover the full 14-query order
with and without priming, plus nine independently started warm and cold
queries. The two paired series include 13,440 measured client requests
and 6,720 embedded requests interleaved with the loopback runs. The
two isolated controls add 2,400 measurements. The separate
`vectorized_join_query` managed workload at 100,000 fixture rows uses
the same typed output constructor from the runtime join. The original
`1f13f24b` and retained `a0cf822f` each checked 100 candidates, 50
output rows and 213,252 bytes of peak tracked memory. This run provides
a result, execution-path and resource check.

All three new join regressions passed in the initial workspace run.
Two existing engine tests failed during that parallel run. Schema
cleanup observed an advanced process-wide commit generation, and
the plain Boolean scalar query returned the expected answer and
column types but missed its transport trace. Both passed on the
unchanged test executable in isolation. All 31 related join, schema
cleanup, and profile tests passed together on one test thread.

The complete default-parallel rerun on `a0cf822f` passed the locked
binary build, 18,210 workspace tests, 12 benchmark-support tests,
strict workspace Clippy, formatting, both touched-file test policy
checks, and all 82 benchmark registrations. The tracked test inventory
check reproduced the same 27 stale paths as the prior baseline.
Isolated regeneration and its check reproduced the earlier generated
inventory.

These figures measure local Cassie. The PostgreSQL 19 comparison
remains the pinned macro baseline.

[PostgreSQL 19 baseline](../postgresql-19-baseline-2026-12-19/README.md)
