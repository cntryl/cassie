# Tier 3 disabled SQL result-cache keys

When SQL result caching is disabled, statements still plan and run.
The prior pipeline built a separate execution-result key before the
result stage decided to bypass the cache. Construction included
request admission, value and settings fingerprints, epoch reads, and
copies of the user, database and search path. The plan key has its
own identity and lifetime.

The candidate checks the existing runtime setting before entering
result-key construction. Early and final context interruption checks
still run. The result stage records the disabled bypass at its regular
decision point. The enabled path still constructs and admits the
same result keys. A disabled request with no key admission has no
result-key memory-budget refusal. Feedback counters are collected
separately from the key receipt.

## Baseline and objective

The same-build comparison uses the release executable for the prior
runtime `55d42020`. Local checkpoint `fe1b1fba` adds evidence to that
runtime. Diagnostic baseline `6980b1b6` adds a receipt for completed
result-key construction and before/after counters in the untimed
application observer. All 36 observations agree with the original
after stripping those diagnostic additions.

First and warm requests across the 14 queries each built one key
despite the disabled cache. The keys admitted 171 bytes on the
permission queries, 172 on Sales, and 177 on Accounting, or 2,428
bytes across the full order. The goal is zero keys and zero key
admissions, with the same answers, plans, bypasses and feedback.
A same-build six-pair run measured the empty membership request at
31.458 µs embedded and 146.844 µs over loopback. The paired p50
median absolute deviations were 1.25 and 1.44 percentage points.

The fixed `tier3_application_queries` workload uses seed 42, scale
1, memory storage, a 256 MiB query budget and a disabled SQL result
cache. Its fixture SHA-256 is
`449eb8635375e972eb5441dd6a00e48678f58e836d10a1ebb6f63c262b64c228`.
Use six alternating fresh pairs per client and repeat. The audit's
latency criterion is a paired p50 reduction of at least 5%, at least
five faster pairs, and a gain exceeding twice the median absolute
deviation. Review p95 and verify meaningful control flags in isolation.

[Original Tier 3 audit](../tier3-application-2026-12-20/README.md) · [Cache contract](../../performance-contracts.md) · [Feedback work](https://github.com/cntryl/cassie/issues/1856)

## Observed work

The full-order runs check all 14 queries with and without priming.
Four queries also start in fresh processes for independent warm and
cold observations. The 36 statements per build agree on ordered
results, plans, execution work, feedback and result release. Every
request records one disabled bypass, no result-cache key budget
refusal and zero bytes retained after dropping its result.

| Query | Result-key admissions | Admitted key bytes | Warm peak bytes before → after |
| --- | ---: | ---: | ---: |
| Quarterly rollup | 1 → 0 | 172 → 0 | 134,765 → 134,593 |
| Quarterly fact totals | 1 → 0 | 172 → 0 | 15,487 → 15,315 |
| User without membership | 1 → 0 | 171 → 0 | 366,528 → 366,357 |
| Users with permission | 1 → 0 | 171 → 0 | 1,709,959 → 1,709,788 |
| Large posting totals | 1 → 0 | 177 → 0 | 19,635 → 19,458 |

The tracked peak drops by exactly the previous key admission for
each request. Across the full order, warm feedback still records
32 hits and 32 writes. Without priming it records four hits, 28
misses and 32 writes. The isolated first no-membership request has
two misses on both sides. The full order reuses the earlier query
shape for two hits. Schema write counts are zero in both benchmarked
request sequences.

[All observed key and memory counts](work.csv)

## Paired whole-query latency

Each series alternates six fresh process pairs per client. Every
process checks the full 14-query fixture and records a first request,
three warmups and 20 measured requests per query. The release builds
use the same detached checkout and Apple M5 Pro host. All 472
compiler artifact profiles and benchmark inputs agree. The observer
test rename is behind the test-only module. Loopback requests follow
an embedded request in the same process. The table shows median trial
p50 values and medians of paired changes. The CSVs retain every
query, p95, first requests and paired variation.

| Query | Embedded p50 before → after | Paired p50 | Embedded repeat | Loopback p50 | Loopback repeat |
| --- | ---: | ---: | ---: | ---: | ---: |
| User without membership | 33.500 → 33.000 µs | −1.21% | −1.43% | −0.97% | +0.70% |
| Permission granted | 49.885 → 50.198 µs | +0.41% | −0.88% | +1.13% | +1.82% |
| Permission ungranted | 41.583 → 41.000 µs | −1.56% | −0.15% | +2.35% | −1.70% |
| Quarterly fact totals | 53.104 → 52.906 µs | −0.37% | −4.08% | +4.90% | −2.61% |
| Quarterly rollup | 512.730 → 518.750 µs | +2.29% | +1.83% | −2.88% | +1.19% |
| Users with permission | 354.438 → 352.917 µs | −0.44% | −0.36% | −1.27% | +0.39% |

The work and peak-memory targets were met. Both rounds fell short
of the qualifying whole-query p50 rule across all 14 queries. Empty
membership was 1.21% and 1.43% faster in the full embedded order.
Its separate six-pair, 100-sample run showed −1.06% p50 and −1.69%
p95 with median absolute deviations of 2.27 and 2.41 percentage
points. The paired first-request change was −3.29% with a 2.69-point
deviation. These changes are within measured variation.

The p50, p95 and first-request slowdowns above 5% varied between
rounds. Each flagged query and client cleared the guard in the other
round. For empty membership, the interleaved embedded p50 changed
by +7.91% and −2.25%. The two candidate rounds include 13,440 measured
client requests and 6,720 embedded requests interleaved with loopback.
The isolated follow-up adds 1,200 measured requests. The runtime change
is retained for the repeatable removal of key work and admission across
all observed requests.

[Embedded pairs](embedded.csv) · [Loopback pairs](loopback.csv) · [Embedded repeat](embedded-repeat.csv) · [Loopback repeat](loopback-repeat.csv) · [Same-build embedded](same-embedded.csv) · [Same-build loopback](same-loopback.csv) · [Isolated empty membership](isolated-no-membership.csv)

## Source review and validation

The contract was recorded in `18c89dec`, followed by four regression
tests before implementation. The tests cover the disabled context
with a zero query budget, simple and typed extended plan identity,
cold and warm SQL bypass reporting, cancellation, and an enabled
cache with zero entry capacity. The enabled one-key budget refusal
and existing plan and feedback coverage remain in the full suite.

Jev favored the result-only guard with probability 0.98. Independent
review followed the checked contexts into the plan and result stages
and exercised 648 modeled cases involving mode, cancellation,
admission and bypasses. The defined change in diagnostics is the
absence of a key-budget refusal when admission is skipped. The
runtime flag is read directly in both places, without copying all
runtime limits.

The separate enabled result-cache smoke returned 8,192 verified
hits in each build against 1,024 resident entries. This checks
the runtime lookup API with prebuilt keys. Both builds match all
276 compiler artifact profiles. The SQL key admission and disabled
bypass behaviors are checked by the focused tests and application
observations.

Candidate `74b52872` passed the locked binary build, 18,222
workspace tests, 12 benchmark-support tests, strict workspace
Clippy, formatting, both touched-file test policy checks and all
82 benchmark registrations. The tracked inventory check reproduced
the same 27 stale paths as the prior baseline. Isolated regeneration
and recheck passed and reproduced the earlier generated inventory.

These measurements compare local Cassie builds. The pinned
PostgreSQL 19 comparison remains the macro baseline.

[PostgreSQL 19 baseline](../postgresql-19-baseline-2026-12-19/README.md)
