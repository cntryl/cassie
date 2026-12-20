# Tier 3 indexed permission query DISTINCT

The fixed application workload includes five relational permission
queries. The reverse query delivers 194 ordered users at 202 index
seeks. The forward query delivers 41 ordered permissions at 48 seeks.
The completed compact traversal checks authoritative indexed hits.
Generic DISTINCT receives 194 and 41 rows respectively and keeps every
one. The grant query keeps its single row and the two other permission
queries produce no rows.

The candidate leaves the indexed traversals, qualified source rows,
normal ordering and projection in place. A successful terminal-only
attempt with a verified unique scalar terminal index can check the
leading projected integer order key. A strict order across the actual
non-NULL integer values proves that every projected tuple is different.
The check covers plain integer and text output cells and their
metadata. Ordinary traversal retries and declined proofs use the
existing DISTINCT. Existing projection leases own the payloads, and
the final row directory is admitted before flattening.

## Baseline and qualification target

The documented checkpoint `08768741` adds evidence to runtime
`a0cf822f`. The unchanged release executable for that runtime served
as the same-build baseline. Baseline
`37dcbc78` adds a subscribed completion receipt after generic
DISTINCT and its budget check. It counts the rows that reach DISTINCT,
those sent through its generic path, and the completed rows. All 38
observations of that baseline agree with the original runtime after
removing the added receipt.

The application owner `tier3_application_queries` runs the same
seed-42, scale-1 fixture with 256 MiB, memory storage, and result
caching disabled. The fixture SHA-256 is
`449eb8635375e972eb5441dd6a00e48678f58e836d10a1ebb6f63c262b64c228`.
Six same-build trial pairs give a reverse embedded p50 change of
−0.87% with a 1.09 percentage-point median absolute deviation and
a loopback change of +0.18% with a 0.52-point deviation.

The target is zero rows sent to generic DISTINCT on the reverse
query, with the same 194 ordered results and at most 202 seeks.
Require a lower peak for that query and preserve all 14 answers
and request-memory release. The qualifying rule is five faster
pairs of six, a paired p50 reduction of at least 5% on a targeted
query and a reduction exceeding twice the median absolute deviation.
Inspect p95 and repeat meaningful control regressions in isolation.

[Original Tier 3 audit](../tier3-application-2026-12-20/README.md) · [Indexed traversal contract](../../performance-contracts.md) · [Broader indexed traversal issue](https://github.com/cntryl/cassie/issues/1854)

## Observed work

The four observation modes include the full 14-query order with and
without priming and five permission queries started independently in
each state. The 38 receipts per build agree on the plans, ordered
answers, seeks, right inputs, result memory, and release. The path
receipts and peak changes below cover the permission queries.

| Query | Ordered rows | Index seeks | Rows through generic DISTINCT | Peak bytes before → after |
| --- | ---: | ---: | ---: | ---: |
| Effective permissions | 41 | 48 | 41 → 0 | 386,555 → 373,571 |
| Permission granted | 1 | 8 | 1 → 0 | 366,538 → 366,538 |
| Permission ungranted | 0 | 7 | 0 → 0 | 366,540 → 366,540 |
| User without membership | 0 | 2 | 0 → 0 | 366,528 → 366,528 |
| Users with permission | 194 | 202 | 194 → 0 | 1,814,925 → 1,709,959 |

The reverse query uses 104,966 fewer tracked bytes at peak (5.78%).
Its join still reports 405 right inputs and the result owns
27,409 bytes. All 14 queries retain zero query bytes after
dropping each result. Both empty permission requests complete via
generic DISTINCT.

[Per-query work across warm and cold states](work.csv)

## Paired whole-query latency

Each series alternates six fresh process pairs per client. Every
process checks all 14 statements and records a first request,
three warmups and 20 measured requests per query. The two release
binaries were built in the same detached checkout on the Apple M5 Pro.
All 472 compiler artifact profiles, benchmark sources, SQL, fixture
and expected results matched. Loopback requests follow an embedded
request in the same process. These figures show median trial p50
values and medians of the matched pair changes.

| Query | Embedded p50 before → after | Paired p50 | Embedded repeat | Loopback p50 | Loopback repeat |
| --- | ---: | ---: | ---: | ---: | ---: |
| Effective permissions | 120.000 → 113.938 µs | −5.26% | −5.59% | −2.73% | −2.02% |
| Permission granted | 49.709 → 49.427 µs | −0.32% | −0.20% | −3.78% | +0.63% |
| Permission ungranted | 41.625 → 41.563 µs | −0.22% | +0.99% | −1.46% | −1.35% |
| User without membership | 32.656 → 32.438 µs | +0.52% | −0.26% | −0.97% | −1.00% |
| Users with permission | 385.177 → 354.053 µs | −8.13% | −8.53% | −6.89% | −6.29% |

Both embedded queries clear the p50 acceptance rule in both rounds.
All six embedded pairs favor the candidate for both queries. The reverse
query also clears the rule in both loopback rounds and its paired p95
falls 7.74% and 6.83%. Embedded reverse p95 falls 9.27% and 8.38%.
The two rounds record 13,440 measured client samples and 6,720
embedded samples interleaved with loopback.

[Embedded pairs](embedded.csv) · [Loopback pairs](loopback.csv) · [Embedded repeat](embedded-repeat.csv) · [Loopback repeat](loopback-repeat.csv) · [Same-build embedded](same-embedded.csv) · [Same-build loopback](same-loopback.csv)

In full-order embedded runs, two unaffected scan controls had elevated
p95 readings in both rounds. Quarterly fact totals had +7.98% and
+12.77%, and large posting totals had +11.32% and +7.66%. Each control
then ran six isolated pairs with 100 measured samples per process.
Quarterly fact totals measured −0.99% p50 and −2.33% p95. Posting
totals measured +1.23% p50 and +1.91% p95. These runs preserve the
exact answers and observed work.

Quarterly fact totals also had a +16.98% first-request reading in the
repeat full-order loopback run. Its isolated loopback first-request
median change was +6.82%, with a median absolute deviation of 12.00
percentage points and three faster pairs. The isolated embedded
first-request change was +8.46%, with a deviation of 8.55 points.
The isolated loopback steady-state p50 and p95 changes were +0.73%
and +2.08%. The first-request results leave uncertainty about cold
latency on this unrelated query.

[Isolated quarterly facts](isolated-quarter.csv) · [Isolated postings](isolated-postings.csv) · [Isolated quarterly facts over loopback](isolated-quarter-loopback.csv)

## Source review and validation

The contract was recorded in `38b7f1c1`. The focused regressions
preceded implementation. They cover the second projected column in
descending order, omission of the key, nonunique terminal indexes,
a tie across batches, unsupported payloads, cancellation, and a
tracked final directory. The existing fresh-refusal retry test
also verifies the generic DISTINCT path after the retry.

Jev selected the projected order check with probability 0.79.
Review and finite probes checked the actual key and metadata, fallback,
and the DISTINCT completion counters. The result carries the
fresh projection lease on its rows. Flattening reserves a separate
capacity-sized directory before moving those rows and keeps its
lease until the admitted result is built. The receipt describes
DISTINCT after its budget and interruption checks. Separate checks
verify successful final delivery and release.

The registered `index_join_distinct` subsystem smoke also passed
at both fixture sizes. The 512-row case returns 64 ordered rows at
72 seeks and keeps its 826,859-byte peak. The 2,048-row case returns
512 rows at 544 seeks and lowers its peak from 4,785,418 to
4,491,242 bytes. Both builds use the indexed chain without result
cache hits or fallback. One sample per size establishes the answer,
path, and resource evidence.

Candidate `55d42020` passed the locked binary build, 18,217
workspace tests, 12 benchmark-support tests, strict workspace
Clippy, formatting, all six touched-file test policy checks and
all 82 benchmark registrations. The tracked inventory check
reproduced the same 27 stale paths as the prior baseline. Isolated
regeneration passed and reproduced the earlier generated inventory.

These results compare local Cassie builds. The pinned PostgreSQL 19
comparison remains the macro baseline.

[PostgreSQL 19 baseline](../postgresql-19-baseline-2026-12-19/README.md)
