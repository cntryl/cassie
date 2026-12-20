# Tier 3 cached fact selection

The seed-42 application fixture provides two integer predicates whose
matching rows can be packed before projecting the rest of the fact
columns. The cached query examines every predicate value. Packing
reduces copies and typed batches for complete aggregates. It uses the existing snapshot-validated heap lane cache,
with the original SQL predicate and column order preserved.

Earlier work on these same inputs tried broader index selection. It
reported a 14% monthly-sales loss at a one-eighth threshold. The
one-sixteenth threshold selects point reads. This slice accelerates
the cached sequential path. The composite suffix proposal has its own
issue. [Prior indexed-read measurements](https://github.com/cntryl/cassie/pull/1887) · [Composite suffix issue](https://github.com/cntryl/cassie/issues/1849)

## Comparison

Baseline `f90fc3e5` has the same engine and release application
benchmark as the prior Tier 3 audit. Its fixture checksum is
`449eb8635375e972eb5441dd6a00e48678f58e836d10a1ebb6f63c262b64c228`.
The unchanged-binary trials used memory storage, a 256 MiB query
budget, no result cache, seed 42, and scale 1. Each complete application
run checked all 14 queries. Separate embedded and interleaved
loopback samples ran on the Apple M5 Pro under macOS 27.3 with
Rust 1.100.0.

The same-binary embedded trials put monthly sales at 315.520 and
311.687 µs p50, and the quarterly fact scan at 75.271 and
75.375 µs p50. The independent cold runs of the selected queries
started from fresh fixtures. They saw 12,365 and 12,000 transported
rows respectively. Removing per-query warmups in the full workload
order can still reuse the state built by earlier queries in that run.

The preregistered work targets are 1,814 transported total rows for
monthly sales (1,449 facts and 365 calendar rows) in six fact batches
and two dimension batches, and 2,994 transported fact rows in twelve
batches for the quarterly fact scan. The existing indexed category
query is the selective-path control. The quarterly rollup and large
posting totals control broader joins and an unsupported predicate.
The qualifying rule is five faster pairs of six, a paired median
improvement of at least 5%, and a gain larger than twice the median
absolute deviation. Inspect p95 and repeat a control that indicates
a repeatable regression beyond 5%.

[Original Tier 3 audit](../tier3-application-2026-12-20/README.md)

## First candidate

Source `b8339f8f` met both warm work targets and reproduced all 14
ordered answers. It examined 12,000 distinct cached predicate
positions per target after a repeated selectivity sample of up to 64
positions. Its cold, unsupported and existing index controls matched
the baseline work counts.

In six alternating embedded process pairs, monthly sales moved from
329.969 to 248.219 µs p50, a 24.95% paired median reduction.
The quarterly fact scan moved from 77.990 to 49.896 µs p50,
a 35.58% paired reduction. Loopback paired medians fell by 16.75%
and 11.89% respectively. All warm unrelated controls stayed inside
the 5% guard on both clients in this first run.

The monthly query peak increased by 12,027 tracked bytes. The
request now joined up to 256 matches at once where an old fact page
produced up to 45. The additional 211 matches each charged 17 bytes
of join scratch and five 8-byte column position entries. This
explains the observed increase. The follow-up caps the join probe
scratch at the existing 256-row packed transport limit when the
packed path is active. The cursor may continue across multiple
outputs when a key has many matches.

## Retained runtime candidate

The final source `1d90b78b` kept the source rows examined at 12,000
distinct cached predicate positions per target, plus the repeated
initial selectivity sample. Monthly uses eight total typed batches
instead of 49, and the quarterly fact scan uses twelve instead of
47. The monthly peak moved from 74,735 to 68,330 accounted bytes.
That is 18,432 bytes below the first candidate and 6,405 bytes
below the original. The quarterly fact scan retained its 15,487-byte
warm peak. Exact results, scan rows, cache policy and release agree.

The cold requests and the next requests that populate the lane
cache have the same transport and peaks on both builds. The next
two requests demonstrate the packed path. On a separate local
storage fixture under a 1 MiB query budget, all four Sales answers
matched, with the same packed counts and zero retained bytes after
dropping each result.

The table reports the median of trial p50 values for each build and
the median of the six paired p50 and p95 changes. Each trial uses
20 measured requests after three warmups.

| Query and client | Baseline p50 | Final p50 | Paired p50 | Paired p95 | Faster pairs |
| --- | ---: | ---: | ---: | ---: | ---: |
| `monthly_sales_trend` embedded | 333.052 µs | 247.583 µs | -25.51% | -22.76% | 6/6 |
| `quarter_fact_scan` embedded | 78.490 µs | 52.344 µs | -33.81% | -29.16% | 6/6 |
| `monthly_sales_trend` pgwire | 487.865 µs | 390.615 µs | -19.58% | -17.78% | 6/6 |
| `quarter_fact_scan` pgwire | 198.708 µs | 162.333 µs | -14.36% | -24.57% | 6/6 |

[All embedded pairs](embedded.csv) · [All loopback pairs](loopback.csv) · [Warm and cold work](work.csv)

The two earlier rounds at `d2025cbc` qualified the same runtime behavior.
The second round yielded paired embedded p50 changes of −26.39% and
−33.68% for monthly sales and the quarterly fact scan, and loopback
changes of −16.50% and −13.03%. All four changes were faster in
six of six pairs in both earlier rounds. The final round retained all
four p50 gains. Its loopback p95 samples showed more variation than
the earlier rounds.

The initial unrelated p95 flags for profit and loss and posting
totals cleared on the repeat. The initial first-request flags for
category sales and the quarterly fact scan over loopback also
cleared. The repeat introduced different first-request flags
for the grant and posting-total controls and one interleaved
embedded p95 flag for balance sheet. Each of those was inside
the guard in the initial run. The final round kept all warm standalone
embedded and loopback control medians and p95 values within 5%. Its
new flags were the
first embedded cash-flow request and two interleaved embedded
control measurements. Physical work, ordered answers, result
admission and after-drop memory matched on the controls.

[Embedded repeat](embedded-repeat.csv) · [Loopback repeat](loopback-repeat.csv)

## Qualification

Jev selected cached packing from the four candidates at 0.99.
Source review checked the exact frozen tests-first histories and the
existing statement snapshot, cache epoch, schema proof, interruption
and limit paths. An independent model checked 12,312 packing schedules
and 6,400 cache epoch histories. A second probe checked duplicate and
recursive matches across the 256-row join bound. The authored Rust
regressions cover sparse order, empty output, nullable fallback,
refused admission, a changed predicate on one cursor, the completed
scalar and grouped paths, and fanout with lower accounted memory.

The optimized application diagnostic matched all 472 recorded compiler
artifact profiles across the comparison builds. It verified exact
statements and answers in observation mode, both timed clients and the
fresh request progression. Two rounds of matched measurements checked
48 fresh processes, 672 query records and 20,160 measured samples
across embedded, loopback and embedded requests interleaved with
loopback. The Clippy refactor resolved the same admission constant
through an import. Its optimized binary differed, so the exact
final source ran a fresh third round with 24 processes, 336 query
records and 10,080 samples. All observed work receipts matched.
First-request times in the full fixture can reuse earlier
queries' cache state. Loopback first follows one embedded request.
The separately filtered progression establishes cold and cached work.

All figures compare Cassie implementations. The fixed PostgreSQL 19
matrix is the product latency target.
[PostgreSQL 19 baseline](../postgresql-19-baseline-2026-12-19/README.md)

The locked binary build, full workspace test suite and standalone
benchmark-support tests at `d2025cbc` passed 18,219 tests. Strict
Clippy flagged one function's source line count. Revision `1d90b78b`
imports the existing batch size constant for the same memory-floor
calculation. Exact-source checks on that revision repeated the locked
binary build and the affected Rust test groups before strict Clippy
and the remaining checks.

The final revision passed 3,606 affected tests across the engine,
storage and benchmark diagnostics, strict workspace Clippy,
formatting, five test-file policy checks and all 82 benchmark
registrations. The tracked test inventory check reported the
same 27 pre-existing stale documents. In an isolated checkout
regeneration passed and reproduced the earlier inventory bytes.
