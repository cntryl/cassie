# Catalog benchmark evidence

The [coverage matrix](../../benchmark-coverage.md#catalog-audit) maps
name and schema lookup, object identity, revision memos, snapshots and
metadata discovery to their production callers. The catalog suite adds 40
Tier 1 kernels, 29 Tier 2 subsystem cases and three Tier 3 queries. The
existing search-order and 128-database snapshot controls remain in place.

## Sources and environment

- A `c0bd0c71` restores both object-identity implementation files from the
  original `3d764419`. The private iterator is test-only in A to preserve
  the current search-order regression.
- B `ec41e865` holds the three borrowed-iterator call sites from
  `46ba6fa4`. The pure benchmark changes apply identically to A and B.
- C `29781466` uses synchronized presence and selected-name reads and
  restores the routine traversal. The three trees include the accepted
  core, runtime, SQL and vector changes with identical fixture source.

Measurements use an Apple M5 Pro on macOS arm64 and Rust 1.100.0. The
decision measurements use six alternating pairs at the same executable
path for each decision. Runs use one warmup and five measured samples.
The p95 is calculated on the sample-average elapsed time per completed
operation. Reported percentage changes are medians of within-pair
changes. The tracked peak column gives the maximum request charge and
RSS is the median of process high-water marks. RSS can include earlier
workloads in the same process. Tier 2 rates use the declared operation
unit for each fixture.

## Fixture controls

The original change made traversal borrowed for unqualified relation
lookup, relation labels and visible routine enumeration. The public owned
search-order method remains a separate path used by ordinary name binding.
The Tier 1 suite calls the actual public resolvers and label functions.
It checks fixed object IDs, canonical output, quoted fields and diagnostic
variants before timing. The 40 new kernels cycle eight prebuilt input
variants and observe output. The boundary case for the empty search path
uses eight scope objects with the same empty path. Consuming cases record
where a cloned input belongs to the measured operation.

Tier 2 covers mixed path and catalog sizes, several database and schema
layouts, revision memo hits and invalidation, scoped and controlled
snapshot capture, snapshot delta and rebase, graph mapping and catalog
row construction. Snapshot resource controls check budget denial,
cancellation, retained charge and retirement. Schema-clone cases time
successful clones of narrow and wide descriptors. Graph mapping checks
the correct and a different database. The pg_attribute workload starts
from the required owner-scoped field specifications. Scope filtering and
real query results are checked via embedded SQL.

The embedded fixtures use the same unseeded 100,000-row series, with 16
returned rows and result caching disabled. A disposable fixture verifies
exact result values and labels and the analyzed table-function plan.
The timed engine is separately seeded. The pg_class preflight confirms
that a repeatable reader sees two matching rows before and after a writer
adds a third, then sees three after rollback. This snapshot verification
runs before the timed discovery query on a disposable fixture.

Before compilation, assembly found that two routine-scope fixtures shared
a scale with distinct identities. The alias workloads received separate
scale labels, preserving the inputs and operations. Exact source review
confirmed the comparator restoration and all case registrations. Two
initial Clippy runs flagged three generated numeric literals and one
fixture setup helper over the function line limit. The corrected bundle
passed strict Clippy, formatting, the 82-target registry and all 388
focused tests. All 474 compiled target profiles and feature lists and
74 smoke workload records matched across both variants.

## Default survey

One [default-profile pair](baseline.csv) covered 74 workloads per build. The immediate
cancellation fixture had noisy timing on both sides, with all other
survey summaries acceptable. It verifies interruption and reservation
retirement. The subsequent optimization decisions use their own six
alternating pairs and matched executable paths.

Across both smoke builds, each embedded query returned 16 rows on the
`table_function` path with 16 generated candidates, zero storage reads,
zero result-cache hits and no fallback. Tracked request peaks were
161,848 bytes for relation lookup, 162,236 for routine lookup and 630,485
for relation discovery.

## Original iterator comparison

The [original comparison](original.csv) covers 22 workloads over six
pairs, all acceptable. The [fresh controls](original-controls.csv)
repeat three isolated cases. B preserved every fixture result.

| Workload | A median | B median | Median change | p95 change |
| --- | ---: | ---: | ---: | ---: |
| First-hit relation lookup | 178.30 ns | 168.67 ns | −6.19% | −7.64% |
| Late-hit relation lookup | 2.408 µs | 2.414 µs | +0.86% | +1.02% |
| Shadowed relation label | 2.716 µs | 2.961 µs | +8.32% | +8.61% |
| Routine signature label | 8.728 µs | 9.106 µs | +5.03% | +4.64% |
| Relation label, 512 tables | 100.72 µs | 102.02 µs | −0.73% | +1.07% |
| Routine lookup, 128 routines and 16 databases | 276.10 µs | 280.14 µs | +1.66% | +4.81% |
| Embedded relation lookup | 272.59 µs | 270.49 µs | −0.93% | −0.99% |
| Embedded routine lookup | 261.32 µs | 260.91 µs | +0.11% | +0.05% |

First-hit lookup improved in five pairs and exceeded twice the median
absolute deviation of 1.35 percentage points. The fresh repeat improved
7.41% across all six pairs. The shadowed relation label changed −3.33%
at its median and −3.78% at p95 on repeat. Routine signature labels
remained slower on repeat, +6.21% and +7.99%, with five of six slower
pairs. Retain the borrowed relation code and restore the original routine
schema traversal in C. The embedded controls changed less than 1% at
both paired median and p95.

## Catalog identity candidate

Five-second samples on B counted 475 top frames in a database sort during
large routine lookup and 862 in two collection sort comparators during
large relation-label rendering. The preregistered [targets](../../benchmark-coverage.md#catalog-optimization-targets)
use the six-pair B medians for those cases. Jev selected the database-map
presence check and matching collection-name lookup with probability 0.93.
The database sort dominates the large routine fixture because resolving a
routine location checks presence for every catalog routine. The same
read lock can answer this directly without copying or sorting rows.

For a table matching an OID, the old implementation cloned and sorted all
collections by ASCII-lowercased name, then took the first matching ID.
The candidate reads the same map order, compares folded names only for
matching IDs and clones the winning name. Equal folds keep the first
entry. The normal database check still happens after selecting the name,
so a legacy foreign winner cannot turn into a local fallback. Object-kind
precedence and routine overload selection are unchanged.

Five compatibility regressions were authored at `db09af82` before the
implementation. They check name order, equal lowercase names, foreign
matches, the empty-to-registered legacy table boundary and a detached
snapshot's independent legacy routine visibility. No failing production
baseline was observed for these equivalence tests. A separate model
compared 80,640 old stable-sort and new first-minimum selections, with
identical choices for every input.

### Candidate measurements against B

The [identity comparison](identity.csv) covers 14 isolated kernels, all 30
subsystem scenarios and three embedded SQL cases. Each selected gain
below met the local decision threshold and held in all six pairs. The
embedded query timings follow separately.

| Workload | B median | C median | Median change | p95 change |
| --- | ---: | ---: | ---: | ---: |
| Render visible relation label | 2.767 µs | 261.80 ns | −90.43% | −90.54% |
| Render shadowed relation label | 2.909 µs | 317.55 ns | −89.18% | −88.97% |
| Relation label, 32 tables | 4.028 µs | 546.88 ns | −86.60% | −86.59% |
| Relation label, 512 tables | 101.46 µs | 758.86 ns | −99.25% | −99.25% |
| Routine lookup, 128 routines and 16 databases | 289.48 µs | 35.54 µs | −87.80% | −87.91% |
| Render routine signature label | 9.020 µs | 7.957 µs | −12.15% | −11.86% |

| Embedded workload | B median | C median | Median change | p95 change | Throughput change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Relation lookup | 274.62 µs | 272.34 µs | −0.97% | −0.85% | +0.98% |
| Routine lookup | 263.89 µs | 252.96 µs | −4.14% | −3.73% | +4.32% |
| Relation discovery | 270.93 µs | 270.69 µs | +0.74% | +0.20% | −0.74% |

Embedded routine lookup was faster in every acceptable pair and fell shy
of the 5% target. Relation lookup and discovery stayed within 1%. The
three embedded paths matched on returned rows, resource peaks, candidate
counts, storage reads, cache hits and fallback counts throughout.

## Direct comparison with the original catalog code

The [final comparison](final.csv) repeats 25 cases over six pairs.
The median columns summarize the runs in each build, and percentage
changes use the paired ratios.

| Workload | A median | C median | Median change | p95 change |
| --- | ---: | ---: | ---: | ---: |
| First-hit relation lookup | 177.49 ns | 167.82 ns | −6.38% | −6.12% |
| Relation label, 32 tables | 4.189 µs | 584.90 ns | −86.37% | −86.41% |
| Relation label, 512 tables | 99.76 µs | 821.35 ns | −99.18% | −99.19% |
| Routine lookup, 128 routines and 16 databases | 279.01 µs | 35.90 µs | −87.08% | −87.17% |
| Render routine signature label | 8.713 µs | 7.833 µs | −9.67% | −9.85% |
| Embedded relation lookup | 267.70 µs | 265.59 µs | −1.54% | −1.19% |
| Embedded routine lookup | 258.37 µs | 248.50 µs | −3.82% | −3.72% |
| Embedded relation discovery | 265.78 µs | 266.48 µs | −0.09% | +0.64% |

Both large lookup gains held across six pairs. Two C summaries for the
512-table label were noisy in this comparison. The targeted A/C repeat
showed a 99.10% lower median with one noisy C summary. The candidate
comparison against B had six acceptable runs on each side for this case.
The full A/C subsystem repeat showed a 99.24% lower median with all six
pairs acceptable. The same repeat improved large routine lookup 87.45%
with six acceptable pairs.

## Controls and remaining performance work

The [targeted B/C](identity-controls.csv) and [targeted A/C](final-controls.csv)
repeats used fresh matched paths. The [full B/C](identity-full-repeat.csv)
and [full A/C](final-full-repeat.csv) repeats restored the 30-case
subsystem run order to check sensitivity to neighboring workloads.

- **Graph dependencies.** The original B/C run showed +11.48% median and
  +3.70% p95. The targeted repeat showed −0.66% and +3.91%, with one
  noisy run on each side. The full repeats measured +4.02% median against
  B and −1.14% against A. The graph methods share the same opcode
  sequences with different linked addresses. The initial difference did
  not persist above 5% in either fresh comparison.
- **Snapshot conflict detection.** The owner-change case measured +12.18%
  median and +16.68% p95 against B. Its targeted and full repeats measured
  +11.84% and +8.03% at the median, with 16.22 and 23.24 percentage points
  of median absolute deviation. Against A, the median and p95 changed
  +32.85% and +34.82% initially, with two noisy A runs. They changed
  +26.80% and +24.94% on the targeted repeat and +25.14% and +29.16% on
  the full repeat.
  The full repeat measured 7.95 µs to 9.78 µs with 13.96 percentage points
  of median absolute deviation. Individual medians on the original build
  ranged from 5.65 to 11.57 µs across the three comparisons. The comparison
  short-circuits on the changed entry in the existing hash iteration
  order, so the work can differ between processes with the same catalog.
  The result and resource observations matched. The exact cause of the
  slower paired medians remains unresolved.
- **Function-scope aliases.** The 16-routine case measured +8.35% median
  against B, +5.78% in the targeted repeat and +8.22% in the full repeat.
  Its targeted medians were 4.91 µs and 5.26 µs. The separately measured
  128-routine alias case showed +6.79% median and +8.01% p95 on the full
  B/C repeat. The [focused B/C follow-up](followup-controls.csv) measured
  +3.08% and +1.64%. The full A/C repeat measured +5.59% median for
  the smaller fixture with three noisy A runs, and +4.98% median and
  +6.39% p95 for the larger fixture. The [focused A/C follow-up](followup-final-controls.csv)
  measured +1.04% median and +11.76% p95 for the larger fixture. Alias construction uses its own
  path, whose linked opcode sequence matched across all three builds.
  The small-fixture latency difference and large-fixture p95 variation
  remain unresolved. The follow-ups also put legacy database lookups and
  scoped snapshot capture within 2% at median and p95.
- **Small routine lookup and cancellation.** The smaller routine fixture
  measured 24.13% lower median against B, with 24.76% and 18.94% lower on
  repeat. Each comparison had at least one noisy run. The immediate
  cancellation case remained noisy around 16 ns and consistently returned
  the expected interruption with no retained memory. Its timing does not
  support a gain or regression claim.

Large `pg_tables` discovery still spends time collecting and sorting logical
indexes for flags. Improving that path requires a scoped comparison of
active materialized outputs and historical index flags. The current pass
measures discovery and retains its source as a control.

## Validation

The integrated candidate `29781466` passed all 393 focused tests, including
all five new regressions. The total comprises 193 catalog tests, 12
benchmark-support tests, 182 downstream catalog identity and introspection
tests and six repeatable-catalog tests. Strict workspace Clippy,
formatting, both test-policy files, registry, inventory and diff checks
passed. All A/B/C builds matched across 474 compiler profiles and 74
smoke cases on shape, request peaks, counters and execution paths.

```sh
cargo build --locked -p cassie-catalog -p cassie-bench-support
cargo test --locked -p cassie-catalog -p cassie-bench-support
cargo test --locked -p cassie-e2e --test catalog_security -- \
  oid_identity_wave:: search_path_resolution:: catalog_introspection::
cargo test --locked -p cassie-e2e --test sql_mutations -- repeatable_catalog::
cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic
cargo fmt --all -- --check
cntryl-tools validate-tests -f crates/cassie-catalog/src/object_identity/relation_tests.rs
cntryl-tools validate-tests -f crates/cassie-catalog/src/object_identity/user_routines_tests.rs
cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- check
cargo bench --locked -p cassie-catalog -p cassie-e2e --bench tier1_hotpath_catalog \
  --bench tier2_subsystem_catalog --bench tier3_system_generated_sources \
  --no-run --message-format=json-render-diagnostics
```

Full workspace tests remain part of the final crate-pass qualification.
