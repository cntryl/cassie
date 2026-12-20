# Expressions benchmark evidence

The [coverage matrix](../../benchmark-coverage.md#expressions-audit)
maps expression kernels and adapters to SQL and executor callers. The
two inherited cases cover an escaped LIKE pattern and 128 signed decimal
inputs using the same numeric template.

## Source identities and measurement

A `f71d3977` restores the production body of `number_format.rs` from
`3d764419`. B `1d97122d` uses the optimization from `46ba6fa4`. Both
retain the current tests, accepted upstream code and identical benchmark
source. The optimized builds use Rust 1.100.0 on Apple M5 Pro (macOS
arm64), with the same compiler features and published Midge 0.11.2.

Default-profile pairs alternate sides at matched executable paths.
Median changes use the median of within-pair changes. The p95 summarizes
five measured mean latencies per completed operation. Throughput uses the
declared operation or row unit. The reports distinguish tracked peak query
memory from process RSS, which can include earlier cases from one run.

## Workloads and semantic checks

The 52 Tier 1 cases cover numeric-template parsing, mixed numeric and
text comparison, mathematical calls, LIKE and regex operations, bytea
codecs, JSON document processing, array bounds and elements, controlled
temporal parsing, and semantic key construction and lookup. Kernels use
eight varied prebuilt inputs with exact expected results or diagnostics.
The legacy LIKE case retains its existing hit/miss pattern and unit.
The legacy numeric batch retains its signed decimal input family.

Tier 2 combines LIKE filtering, nullable selection and numeric template
parsing, extracts fields from JSON documents, groups mixed semantic
values and performs controlled temporal casts. Its eight new cases check
exact output and count input rows as units, including those a predicate
discards. The controlled projections and grouping check that their
request reservations retire.

The two embedded queries use a 100,000-row fixture and materialize the
same 256-row cohort through a scalar index. One returns a parsed NUMERIC per
row. The mixed query exercises filtering, CASE, COALESCE, numeric
computation, grouping and ordered output. The independent preflight
checks each projection value and all three groups, with 224 contributing
rows. Each query counts as one operation. The preflight checks the producer
plan and the runtime's actual indexed candidate count. Each measured
statement checks that the indexed producer ran once and verifies its
result cardinality. The generic candidate and storage-read counters
report zero for this in-memory path. The separate index observations
give its scope. Both queries report zero cache hits and fallbacks.

## Original optimization

The [default survey](baseline.csv) ran 52 kernels, nine batch cases
and two embedded workloads on each build. All 63 cases had acceptable
timing quality in both builds. Its largest isolated costs were captured
regex replacement at 8.23 µs, the Unicode regex predicate at 7.30 µs,
nested JSON equality at 6.12 µs, and regex counting at 3.49 µs on B.

The [original comparison](original.csv) ran 14 scenarios in six
alternating pairs. All summaries had acceptable timing quality. B
reduced short template, signed, Roman, invalid-input and wide-decimal
costs in every pair. It increased both long-template costs in every
pair. B avoids a template copy, but its pair searches traverse the
template byte by byte. The long parenthesized case searches for both
`RN` and `PR`.

| Workload | A median | B median | Median change | p95 change |
| --- | ---: | ---: | ---: | ---: |
| Short decimal | 51.08 ns | 38.77 ns | −24.32% | −24.29% |
| Parenthesized decimal with PR | 54.04 ns | 39.61 ns | −26.89% | −26.89% |
| Wide decimal | 177.89 ns | 157.33 ns | −11.59% | −10.97% |
| Long Unicode template | 63.52 ns | 109.76 ns | +72.54% | +72.49% |
| Long template with PR | 71.16 ns | 184.73 ns | +159.47% | +159.85% |
| Inherited decimal batch, per operation | 64.90 ns | 54.42 ns | −14.85% | −11.37% |
| Mixed projection, per input row | 48.64 ns | 43.18 ns | −12.34% | −11.18% |
| Embedded numeric projection | 2.043 ms | 2.037 ms | −0.25% | −0.52% |
| Embedded mixed grouping | 2.243 ms | 2.234 ms | −0.27% | −0.54% |

The numeric and mixed SQL queries peaked at 2,946,113 and 2,946,305
accounted bytes, respectively, on both builds. They produced 256 and
three rows. Neither SQL latency difference met the repeatability
threshold.

The unchanged escaped LIKE control moved −9.15% in the original
comparison and −5.94% in a [fresh isolated repeat](original-controls.csv).
That control has identical source on both sides. Its movement is a
measurement or binary-layout effect and receives no performance credit.
The [survey repeat](survey-controls.csv) confirmed the two long-template
regressions. The unchanged SIMILAR translator was 19.48% slower on B in
that repeat, about 9 ns per call. Disassembly of `evaluate_owned` shows
that A and B emit different instruction layouts for the same source.

## Candidate selection

Five-second samples on B placed 3,535 top frames in `to_number` for the
long PR template. For the short decimal, 946 frames landed in `to_number`,
with 596 in allocator free, 522 in allocator malloc, and 331 in BigInt
radix parsing. The wide decimal also spent 1,088 top frames in BigInt
radix conversion and parsing. The mixed Tier 2 projection included
both numeric conversion and LIKE evaluation. Compiling and executing a
regex and recursively parsing and checking JSON also appear in the
profile. Their timings remain in the survey. The scoped candidate
addresses the demonstrated long-template regression and the short-input
cost without modifying those other operators.

Before implementation, the [targets](../../benchmark-coverage.md#expressions-optimization-targets)
set numeric latency ceilings against A and B and set a 5% guard on both
embedded workloads. Jev favored an allocation-free adaptive
template search plus bounded decimal accumulation with probability
0.60. Its 0.79 template and 0.74 width leads called for exact checks on
prefix positions and ASCII case, Roman precedence, UTF-8 and decimal
width, sign, scale and diagnostics. The existing Roman parser stays in
use for both short and long templates.

The long workloads cover Unicode filler, absent markers and a late
`PR`. Dense false prefixes can require more candidate checks. In the
independent source probe, a 226-byte registered fixture had two prefix
candidates, while a synthetic template of 226 lowercase `r` bytes had
226. The search advances past each prefix, so this remains linear. The
dense synthetic case has no latency measurement in this checkpoint.

The test-first commit `7c675eb7` added three compatibility checks before
the parser change. They use literal expectations for exact mantissas,
scales and diagnostics. The independent source review checked 19,779
directive combinations and 308,873 output comparisons against the
prior semantics. These are compatibility tests. No production baseline
failure was observed before the optimization.

## Candidate measurements

C `2b07ff04` uses standard-library ASCII prefix search on templates
longer than 32 bytes and retains the direct byte check for shorter
templates. Decimal inputs of at most 19 bytes accumulate digits into
`u64`, a bound that allows every valid coefficient even if all bytes
are digits. Wider inputs still use arbitrary-precision parsing. The
template and decimal changes preserve Roman precedence, sign handling,
scale and SQLSTATE.

The [B/C comparison](candidate.csv) ran 20 scenarios in six alternating
pairs. It met all six preregistered absolute goals. The three short
kernels on C completed below 15 ns and carry diagnostic trust despite
acceptable timing quality. The longer-template and mixed-batch cases
give gate-quality evidence for the gains. Two B summaries of the
inherited numeric batch were noisy, so its result is repeated below.

| Workload | B median | C median | Median change | p95 change |
| --- | ---: | ---: | ---: | ---: |
| Short decimal | 38.38 ns | 13.10 ns | −66.03% | −65.98% |
| Parenthesized decimal with PR | 38.89 ns | 12.63 ns | −67.65% | −67.34% |
| Long Unicode template | 108.60 ns | 28.05 ns | −74.22% | −74.21% |
| Long template with PR | 183.41 ns | 50.78 ns | −72.44% | −72.35% |
| Inherited decimal batch, per operation | 55.67 ns | 21.74 ns | −60.95% | −66.19% |
| 512-row mixed numeric projection, per input row | 41.99 ns | 30.81 ns | −27.82% | −26.55% |
| Roman numerals | 31.11 ns | 33.19 ns | +5.54% | +5.73% |
| Invalid input | 28.59 ns | 29.12 ns | +2.62% | +2.74% |
| Wide decimal | 155.96 ns | 152.34 ns | −2.39% | −2.68% |
| Embedded numeric projection | 2.012 ms | 1.991 ms | −1.20% | −0.40% |
| Embedded mixed grouping | 2.195 ms | 2.182 ms | −0.41% | +0.40% |

The [full B/C survey](candidate-survey.csv) ran all 63 scenarios on each
build. The unchanged JSON projection and temporal controls moved +8.09%
and +7.45% at p95 respectively in the main run. Both SQL queries kept
identical peaks and scope, and stayed inside the 5% latency guard.

The [focused repeat](candidate-controls.csv) reduced the Roman movement
to +3.56% median and +3.34% p95. The inherited numeric batch measured
−60.19% at the paired median, with one noisy B summary. The five pairs
where both sides had acceptable quality put the change at −60.06%.
The first JSON projection repeat was flat. The temporal projection
measured +6.10% median and +6.75% p95 in that repeat. The [full-survey
controls](candidate-survey-controls.csv) measured +4.67% and +5.32% in
the same temporal case, and no other slowdown above 5%. The projection
calls the controlled timestamp parser and comparison. The B and C
disassemblies of the projection and timestamp
decoder retain the same instruction forms with relocated call and data
operands. The decoder moved from a 64-byte boundary to offset 48 within
the line. The exact contribution of the layout change to the latency
remains open.

## Final comparison with the original implementation

The [A/C comparison](final.csv) ran 20 scenarios in six alternating
pairs. C was faster in all six pairs across all eight numeric-template
shapes. The 512-row projection returned the same 256 rows from each
batch and improved 38.89% per input row. The end-to-end queries moved
less than 1.3% and passed both latency and memory guards. They ran at
about 496 and 450 queries per second on C.

| Workload | A median | C median | Median change | p95 change |
| --- | ---: | ---: | ---: | ---: |
| Short decimal, diagnostic C | 51.13 ns | 13.06 ns | −74.32% | −74.40% |
| Roman numerals | 41.75 ns | 32.46 ns | −22.58% | −22.06% |
| Invalid input | 36.78 ns | 29.16 ns | −20.25% | −20.16% |
| Wide decimal | 177.44 ns | 151.78 ns | −14.98% | −15.30% |
| Long Unicode template | 64.40 ns | 28.31 ns | −55.92% | −55.77% |
| Long template with PR | 71.99 ns | 50.71 ns | −29.47% | −29.66% |
| Inherited decimal batch, per operation | 64.64 ns | 21.33 ns | −66.21% | −69.48% |
| 512-row mixed numeric projection, per input row | 47.59 ns | 29.55 ns | −38.89% | −38.26% |
| Embedded numeric projection | 2.040 ms | 2.018 ms | −1.25% | −1.25% |
| Embedded mixed grouping | 2.238 ms | 2.222 ms | −0.96% | −1.08% |

The temporal projection in the main A/C run moved +4.32% median and
+6.57% p95. The [isolated A/C controls](final-layout-controls.csv) put
that movement at −0.68% median and −0.07% p95. The SIMILAR
translator stayed slower in all six pairs, from 50.51 to 61.70 ns
(+22.13% median, +21.51% p95). Its production source and fixture are
identical across A/B/C. Its compiled `evaluate_owned` differs in size
and layout between A and the later builds. The measured 11 ns control
slowdown remains in the record.

The main A/C comparison of the inherited numeric batch had one noisy
A summary. The [final batch repeat](final-controls.csv) measured the
batch at −67.09% median and −70.97% p95, with two noisy A summaries.
The 32-row JSON projection moved +0.32% at the median and +5.93% at p95
in the main comparison, and +1.36% and +9.63% in the repeat. The two
B/C repeats were close to flat for the JSON projection. The JSON p95
movement against A remains unexplained.

The retained candidate resolves the long-template regression and keeps
the faster short-template dispatch. The absolute numeric targets were
met. The JSON, array, regex, math and semantic-key measurements remain
available for their observed behavior and costs. PostgreSQL parity
remains a separate comparison after the crate sequence.

## Validation

The benchmark commit passed 500 focused tests. C passed 503, with 137
expressions tests, 12 benchmark-support tests, 344 SQL guards and 10
typed-array guards. Both passed the focused build, strict workspace
Clippy, formatting and the 82-target registry check. The test policy
check also passed for the four `number_format.rs` tests in C. A/B/C
compiled with 474 identical target and feature profiles and matched all
63 smoke workloads on operation counts, fixture size, result cardinality,
access paths, fallback, cache and peak query memory. The two isolated
SQL assertions were corrected during smoke to check the public decimal
text plus numeric OID, and to compare qualified table and index names.
The earlier Clippy findings involved passing large fixture arrays by
value in untimed setup. Both setups now borrow those arrays.

The first crate-only unit build could not resolve the existing runtime
JSON observer, which is behind `test-hooks`. The focused rerun enabled the
crate's existing forwarding feature. Release benchmarks used their
normal features. The full standalone ordered workspace gate is reserved
for final PR qualification after the crate sequence.

```sh
cargo build --locked -p cassie-expressions -p cassie-bench-support
cargo test --locked -p cassie-expressions -p cassie-bench-support --features cassie-expressions/test-hooks
cargo test --locked -p cassie-e2e --test sql_queries -- sql_queries::postgresql18_temporal_functions:: sql_queries::postgresql18_pattern_matching:: mixed_numeric_comparisons:: integration_sql_case:: sql_conditional_expressions:: sql_coalesce_promotion:: jsonb_semantic_keys:: jsonb_numeric_boundaries:: bytea_functions:: integration_sql_numeric_typing:: values_cast_controls:: integration_sql_aggregates:: array_extra_subscripts::
cargo test --locked -p cassie-e2e --test executor -- typed_array_ordering::
cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic
cargo fmt --all -- --check
cntryl-tools validate-tests -f crates/cassie-expressions/src/eval/number_format.rs
cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- check
cargo bench --locked -p cassie-expressions -p cassie-e2e --bench tier1_hotpath_expressions --bench tier2_subsystem_expressions --bench tier3_system_query --no-run --message-format=json-render-diagnostics
```

Smoke used the staged binaries with `STRESS_PROFILE=smoke` and
`CASSIE_STORAGE_MODE=memory`. The Tier 3 binary ran with
`--workload 'expression_numeric_sql expression_mixed_sql'` and result
caching disabled. Default measurements used the same case filters for
each paired comparison. This checkpoint pauses before `cassie-planner`.
