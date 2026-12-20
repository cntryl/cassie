# Binder benchmark evidence

The [binder audit](../../benchmark-coverage.md#binder-audit) maps coverage to
the owning crate, its production callers, and the surrounding engine controls.
Benchmark and optimization commits are on [PR #1952](https://github.com/cntryl/cassie/pull/1952).

## Build and fixtures

A restores the original `aliases.rs` production code from `3d764419`
and retains the current tests. B retains the alias resolution change from
`46ba6fa4`. The matched revisions are A `019ccd37` and B `5152c270`. The builds hold previously accepted code, published Midge
0.11.2, fixtures, operation units, and release compiler settings constant. Measurements ran with Rust 1.100.0 on an Apple M5 Pro
under macOS 27.3.

Six alternating pairs at matched executable paths carry the optimization
decisions. Paired changes report the median of the within-pair changes.
The p95 is a percentile of sample-average latencies per operation. Process
RSS is a high-water mark. Accounted query memory and access observations
describe the individual queries.

## Coverage

The suite adds 20 isolated kernels, seven subsystem cases, and two
embedded SQL cases. It keeps two inherited crate benchmarks and measures
two associated engine controls for a 33-case survey. Alias kernels
exercise qualification, ambiguous and hidden fields, quoted identifiers,
local and external scopes, reserved identity and qualifier-only carriers.
Subsystems rewrite local and correlated expression trees, expand whole rows,
admit conditionals, and check catalog-scoped types and stored definitions.

The inherited common-type kernel measures one INT/BIGINT choice per
logical operation. The inherited aliased-column case measures 4,096
lookups per sample. Its 32 invocations each resolve 128 references.
The whole-statement engine control binds prepared syntax for an unaliased
filter and limit. Its parameter-admission companion admits the expected
128 wire OIDs per fixture invocation. Their separate placement allows
them to serve as controls for general engine binding.

Both embedded workloads use a fresh 100,000-row memory fixture with
18 declared columns. Exact preflight queries inspect a separate seeded
fixture. The wide SELECT uses positional aliases and produces 17 typed
outputs, including SQL NULLs. The correlated query uses a materialized
scalar-index cohort, CTE aliases and conditional results. The fixture
invalidates the plan cache in untimed setup, disables persisted plan
promotion and disables result caching. Each statement compiles once
and performs one named scalar-index seek over eight inputs to return
eight results. The wide query peaked at 28,292 accounted bytes. The
correlated query peaked at 815,550 bytes. Both record zero result-cache
hits and zero fallbacks. Generic retrieval counters are zero and the
separate scalar index metric verifies the eight input rows.

## Original comparison

The [default survey](baseline.csv) ran all 33 cases, including the
unaliased engine binding and parameter-admission controls. The
[alternating pairs](original.csv) cover 17 alias and embedded cases.
B saves duplicate and field searches in the same namespace. The
effect increases with the number of visible fields each lookup
must traverse.

| Workload | Original A | Current B | Paired median | Paired p95 |
| --- | ---: | ---: | ---: | ---: |
| Narrow qualified reference | 131.99 ns | 118.29 ns | −8.51% | −11.91% |
| Wide qualified reference | 544.92 ns | 340.09 ns | −36.86% | −36.08% |
| Wide bare reference | 738.28 ns | 477.44 ns | −34.49% | −35.66% |
| Outer-aware local reference | 696.87 ns | 466.07 ns | −34.07% | −35.67% |
| Inherited alias batch, per lookup | 363.18 ns | 317.76 ns | −14.39% | −17.49% |
| Wide composed rewrite | 23.61 µs | 20.43 µs | −14.13% | −18.11% |
| Cold wide-alias SQL | 509.84 µs | 513.83 µs | +0.68% | +0.52% |
| Cold correlated CTE SQL | 2.591 ms | 2.579 ms | +0.54% | +0.31% |

B retains the existing single-pass resolution. Statement-level
latency changes were within 1%. Per-pair comparisons use the
matched observations even when the median absolute times move in
a different direction. On [fresh paths](original-controls.csv),
wide qualified and wide bare resolution improved 34.87% and 32.59%
across all six pairs. The wide composed rewrite improved 11.09%.
Cold wide-alias SQL moved −0.58% at the median and −0.52% at p95.
The short common-type, numeric/null, and CHECK admission cases
carry diagnostic timing trust. The positional overflow microbenchmark
records gate trust with validated varied inputs and accumulated
outputs. Its exact refusal count is also checked.

The harness flagged five of 66 original survey summaries and 22 of
204 original paired summaries as noisy. The fresh-path comparisons
had one noisy summary out of 228, on A's wide join rewrite. All
summaries are included in the reported measurements.

## Candidate selection

Five-second samples on B put 999 top frames in field resolution and
228 in identifier parsing for locally resolved outer-aware lookups.
The wide rewrite put 409 in field resolution, 221 in identifier
parsing, and more in comparisons and allocation. The outer-aware
wrapper already parses the identifier and extracts a qualifier to
check outer ownership. The ordinary resolver used to repeat that
work after the scope check. Jev selected sharing the parsed path
at 0.57, compared with 0.30 for a new field-search change.

The preregistered goals were at most 396.16 ns for an outer-aware
local lookup and 17.37 µs for the wide rewrite, a 15% reduction
from the corresponding B medians. A qualified performance effect
requires at least five faster pairs, a paired median change of at
least 5%, and a change greater than twice the median absolute
deviation. Direct lookup, quoted scope, early outer returns and
both cold SQL cases have a 5% median and p95 regression guard.

## Candidate comparison

C `f1182cc1` shares one parsed identifier and a borrowed qualifier
between the outer-aware wrapper and the ordinary resolver. Parsed
field lookup and string rendering retain their current rules. An
early outer claim still preserves the original reference spelling.
For local references the resolver retains internal qualifier
precedence, duplicate and reserved-field handling, and catalog
deferral.

The [default C survey](candidate-survey.csv) covered all 33 scenarios.
The [six-pair decision run](candidate.csv) covered 12 binder and
embedded cases. All 144 summaries in the decision run had acceptable
quality.

| Workload | B median | C median | Paired median | Paired p95 |
| --- | ---: | ---: | ---: | ---: |
| Outer-aware local reference | 432.39 ns | 379.56 ns | −13.64% | −13.31% |
| Outer-correlated kernel | 170.12 ns | 153.34 ns | −9.78% | −9.97% |
| Outer-shadowed kernel | 158.24 ns | 107.84 ns | −32.09% | −32.37% |
| Wide qualified lookup | 322.41 ns | 322.11 ns | −2.03% | −1.03% |
| Mixed join rewrite | 749.30 ns | 611.60 ns | −18.01% | −17.42% |
| Wide join rewrite | 19.30 µs | 15.49 µs | −19.67% | −19.65% |
| Rejected rewrite | 267.15 ns | 219.16 ns | −17.34% | −18.57% |
| Cold wide-alias SQL | 497.20 µs | 500.89 µs | +0.46% | +0.39% |
| Cold correlated CTE SQL | 2.512 ms | 2.501 ms | −0.53% | −0.77% |

The local lookup and wide rewrite met their absolute targets, and
all six pairs improved for each. The 13.64% local improvement in
the decision run uses a lower B median than the 466.07 ns median
that established the 396.16 ns target. The early outer and hidden
name inputs keep their exact results. Both cold SQL medians and p95
changes stay within 1%.

### Type-policy controls

[Fresh B/C paths](candidate-controls.csv) repeated the timing
increase in three small type-selection kernels. The inherited
common-type case moved from 8.45 to 10.07 ns. Numeric/null type
selection moved from 8.89 to 9.87 ns. Conditional result selection
moved from 23.25 to 25.27 ns, with an 8.78% paired median and
8.55% p95 increase. The first two carry diagnostic timing trust.
The conditional result case carries gate trust. The CHECK
admission control moved +2.26% at the median after the repeat.

The [same-binary control](type-same-binary.csv) used B's executable
for both labels. Conditional result selection moved −0.02% median
and +0.69% p95. Disassembly of both B/C type-selection functions
has the same instruction counts, relative control-flow targets,
and named calls. Their entry addresses and constant offsets moved.
The repeat distinguishes an effect of the complete linked binaries
from ordinary same-binary drift. The exact timing mechanism remains
unresolved.

The [composed controls](composed-controls.csv) measured a +4.15%
median and +4.11% p95 movement for mixed conditional coercion, with
3.31 percentage points of median absolute deviation. The harness
flagged one of C's six mixed-coercion summaries as noisy.
Whole-statement binding moved +0.30% median and +0.26% p95. Parameter admission
moved +0.06% median and +0.11% p95. Both cold alias and correlated
SQL guards passed. The retained source change targets alias binding,
and the type-control timings remain in the report.

## Validation

| Command | Result |
| --- | --- |
| `cargo build --locked -p cassie-binder -p cassie-bench-support` | B and C passed |
| `cargo test --locked -p cassie-binder -p cassie-bench-support` | B passed 35 tests. C passed 38 |
| `cargo test --locked -p cassie-e2e --test relational_qualification --test sql_queries --test parser_types --test sql_exists_subqueries` | B and C each passed 2,727 tests |
| `cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic` | B and C passed |
| `cargo fmt --all -- --check` | B and C passed |
| `cntryl-tools validate-tests -f crates/cassie-binder/src/aliases.rs` | C passed the touched-file policy |
| `cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- check` | B and C passed, 82 targets |
| `cargo bench --locked -p cassie-binder -p cassie-engine -p cassie-e2e --bench tier1_hotpath_binder --bench tier2_subsystem_binder_crate --bench tier2_subsystem_binder --bench tier3_system_query --no-run` | A, B and C passed |

The first frozen build passed tests and exposed one strict Clippy
finding on an assertion's trailing semicolon. Its syntax repair leaves
the fixture results unchanged. Initial wide SQL smoke runs on both sides
selected a collection scan because ordering by the declared ID exceeded
the proof supplied by the cohort-only index. The revised wide query
allows a scalar index seek and compares exact rows sorted by ID during
untimed preflight. The correlated query and its scope are unchanged.

The final 33 cases matched across A, B and C on parameters, counts, access
observations and tracked peaks. The four release owners matched
475 compiled target profiles and feature sets, including dependencies.
Independent review compared the original and current code to a
declarative multiplicity oracle over 163,800 namespace cases with
5,184 additional duplicate permutations.

C's three focused regressions were authored in `36c29b31`. Test
names were corrected in `6852dc47` before production implementation.
Their first integrated execution passed. The independent C decision
table matched 62,800 outcomes, including 32 internal-versus-visible
qualifier collisions and exact diagnostics for trailing escaped quotes.
The source review preserves quoted local claims, the distinct outer
lookup key, and deferred catalog spelling.
