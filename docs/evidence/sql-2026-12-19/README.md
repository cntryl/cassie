# SQL benchmark evidence

The [coverage matrix](../../benchmark-coverage.md#sql-audit) maps syntax,
identifier, and AST workloads to their production callers and records
exclusions. The original SQL pass had two isolated operations and 20
parser cases. The expanded suite preserves those workloads.

## Sources and environment

- A `b56a6e8b` restores the production portion of `column_identifier.rs` from
  `3d764419` and retains the current tests.
- B `380528a2` keeps the key-building optimization from `46ba6fa4`.
- C `96f6a9ba` adds the scanner change and keeps the earlier identifier
  improvement. All three builds include the accepted core and runtime code
  and the same fixtures.
- Embedded queries run in memory with result caching disabled. The
  100,000-row generated source requires no persisted fixture rows.

## Measurements

Runs used an Apple M5 Pro on macOS arm64, Rust 1.100.0, and optimized
executables. Each default run uses one warmup and five measured samples.
Peak is the largest recorded request charge across paired runs. Zero can
mean no request tracker was attached. The RSS column is the median of
process high-water marks and can include earlier workloads in the same
executable.

Each optimization comparison runs six alternating baseline and candidate
measurements using the same executable path. Percentage changes are the
median of paired changes. Negative latency changes indicate improvement.
The p95 is computed over the five sample averages of elapsed time per
completed operation. The reported p95 change uses the median of the
within-pair changes. Compare workloads with the same logical operation unit.

The legacy identifier kernel takes raw reference text as input. The new
preparsed kernels isolate lookup and namespace key creation from
construction and destruction of the identifier path. The identifier batch
covers lookup, namespace, and stored keys over mixed spellings.

The warm generated LIMIT can reuse its cached parsed statement. The
quoted projection alternates two prebuilt SQL texts, checks zero statement
cache hits and one miss per query, and compares exact rows and labels for
both inputs. Each batch counts two completed queries and records the
larger tracked request peak. EXPLAIN ANALYZE verifies the table function
path and no fallback.

## Original identifier optimization

The [baseline survey](baseline.csv) covers 104 cases on each build. All
208 results were classified acceptable. This includes 47 isolated cases,
51 subsystem cases, and six embedded queries, with 45, 31, and one new case
respectively. The [original comparison](original.csv) repeated 46 cases
through six alternating pairs.

| Workload | A median | B median | Median change | p95 change |
| --- | ---: | ---: | ---: | ---: |
| Stored lowercase field key | 74.45 ns | 15.61 ns | −78.71% | −78.48% |
| Preparsed plain field key | 60.25 ns | 23.56 ns | −60.82% | −60.58% |
| Raw qualified field key, legacy fixture | 174.95 ns | 138.81 ns | −20.48% | −20.33% |
| Mixed key generation, 128 identifiers | 145.94 ns | 93.42 ns | −35.44% | −35.56% |
| 128-column statement projection | 887.45 µs | 903.86 µs | +3.40% | +3.08% |
| Embedded quoted projection | 295.72 µs | 288.82 µs | −1.89% | −1.90% |

Each of the four identifier workloads improved in all six pairs, above
both the 5% threshold and twice its median absolute deviation. A source
comparison and an 82,742-case independent model confirmed equivalent
canonicalization for folded, quoted, escaped, and Unicode spellings.
Retain the existing direct construction.

The 128-column comparison had a median absolute deviation of 6.31
percentage points and three faster pairs.
The warm LIMIT improved 1.46% and fresh quoted projection improved 1.89%.
The largest paired median slowdown was 4.18% on the window grammar case.
Neither paired median nor p95 reached the 5% regression threshold.

## Scanner candidate

The [targets](../../benchmark-coverage.md#sql-optimization-targets)
were recorded before implementation. A five-second stack sample of the
projection workload found 919 top frames in `pattern_end` and 841 in
`find_top_level_span`. C adds a negative check ahead of the traversal.
A match requires the first byte of the trimmed pattern at or after the
requested offset. For ASCII letters the check allows either case, and for
punctuation it checks the exact byte. The original traversal handles every
potential match and all empty and non-ASCII-leading patterns. The skip
requires no allocation and retains the original byte positions.


The [scanner-only comparison](scanner.csv) holds identifier key code fixed
and repeats 64 cases, including all 51 parser-owner cases. The following
gains each held in all six pairs and exceeded twice their median absolute
deviation.

| Workload | B median | C median | Median change | p95 change | Throughput change |
| --- | ---: | ---: | ---: | ---: | ---: |
| 32-column projection | 152.49 µs | 92.45 µs | −39.37% | −38.66% | +64.96% |
| 128-column projection | 974.48 µs | 684.53 µs | −29.21% | −29.23% | +41.29% |
| Mixed batch of 128, per statement | 29.89 µs | 18.81 µs | −37.89% | −37.26% | +61.00% |
| Balance-sheet statement | 1.281 ms | 722.39 µs | −43.47% | −42.81% | +76.95% |
| Cash-flow statement | 1.277 ms | 724.43 µs | −42.14% | −42.13% | +72.82% |
| Fresh-parse embedded quoted projection | 295.43 µs | 273.17 µs | −8.15% | −8.18% | +8.87% |

The profit and loss statement improved 43.67%, and the existing
128-statement simple SELECT fixture improved 39.42% per statement.
All goals for wide projections, mixed statements, and financial queries
were exceeded. The warm embedded LIMIT changed −0.26% at the median
and +0.36% at p95.


In the first scanner comparison, p95 rose 9.07% for the unterminated
routine body and 23.33% for the 32-statement AST walk. The routine
diagnostic had one noisy run on B. The 32-statement AST walk had one
noisy run on B and three on C. The 128-statement AST walk had one
noisy run on C. The [fresh controls](scanner-controls.csv)
reduced those changes to +4.29% and +1.82%. The 128-statement AST walk
rose 4.24% at the median and 4.94% at p95 in the repeat. The preflight
nesting refusal changed +0.02% at the median on repeat.

The short stored-field match first changed +6.03% at the median and
+5.26% at p95. It measured 7.08 ns versus 7.52 ns on the fresh path,
a +5.38% paired median with 5.24 percentage points of median absolute
deviation. Its p95 rose 4.30%. The function does no SQL lexical
search. Comparing the 185 instructions of `reference_matches_stored`
showed the same operation stream after normalizing linked addresses. The
repeat leaves a sub-nanosecond difference with substantial variation.


## Final comparison with the original SQL code

The [final pairs](final.csv) compare both retained changes against A across
28 cases. Each gain below held in all six pairs. The median columns show
the median across runs and the percentage columns show paired changes.

| Workload | Original A | Final C | Median change | p95 change | Throughput change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Stored lowercase field key | 74.26 ns | 15.84 ns | −78.67% | −78.44% | +368.76% |
| Mixed key generation, 128 identifiers | 146.84 ns | 94.80 ns | −35.54% | −34.76% | +55.13% |
| 32-column projection | 140.39 µs | 88.97 µs | −36.24% | −36.78% | +56.85% |
| 128-column projection | 881.68 µs | 666.53 µs | −24.18% | −23.84% | +31.97% |
| Mixed batch of 128, per statement | 28.47 µs | 18.07 µs | −36.76% | −37.39% | +58.12% |
| Balance-sheet statement | 1.242 ms | 722.08 µs | −41.92% | −40.87% | +72.23% |
| Fresh-parse embedded quoted projection | 296.66 µs | 264.40 µs | −10.81% | −10.58% | +12.12% |

The warm LIMIT median changed −1.44%. The quoted projection returned
exactly 16 rows per query on the table-function path and peaked at
156,666 bytes in both variants. It recorded one parse miss per completed
query, zero result-cache hits, zero storage reads and no fallback.

The short stored-field match took 6.69 ns on A and 7.36 ns on C, with a
+10.76% paired median and +10.21% p95. Its short-input instruction sequence
is equivalent across builds. The inspection found different linked
addresses and the expected old versus new call in its separate quoted-name
fallback. The difference is less than a nanosecond, and the exact timing
cause remains unresolved.

The unterminated routine-body p95 rose 7.93% with a +1.83% median change.
The 8-statement AST walk p95 rose 5.00094% with one noisy run and a +1.14%
median change. The incomplete SELECT had one noisy run on C. The
[fresh original-to-final controls](final-controls.csv) had six acceptable
pairs apiece. The short field match then changed +3.47% at the median
and +1.78% at p95. Unterminated body p95 improved 9.33%, and the
8-statement AST walk p95 rose 0.49%. No paired median or p95 slowdown
exceeded 5% on the fresh original-to-final controls.

## Source review and validation

The four scanner regressions were authored at `c24d237b` before the
optimization. They cover offsets inside and past UTF-8 input, separator
and comment handling, matches inside nested syntax, and empty, punctuation,
and Unicode patterns. They assert equivalence. No failing production
baseline was observed for them.

| Review concern | Jev probability | Verification |
| --- | ---: | --- |
| Could first-byte absence reject a valid boundary case? | 0.43 | Traced eligibility and the first-word byte comparison. A scalar and UTF-8 model agreed for 2,030,130 inputs, patterns, and starting offsets. |
| Could a byte offset inside UTF-8 suppress a later match? | 0.45 | The candidate slices bytes, and the model included 4,776 positive matches after those offsets. |
| Could leading comments or Unicode separators invalidate the test? | 0.37 | Separators only advance the comparison, and all 16 explicit regression expectations matched the model. |
| Could a full suffix scan add cost before a positive match? | 0.40 | Measured combined cases include shallow and wide projections, case-mixed inputs, grammar branches, and simple and freshly parsed embedded controls. |

Source C passed 309 SQL tests, 12 benchmark support tests and nine
downstream tests. Strict workspace Clippy, formatting, the five lexical
test-policy checks, the 82-target registry and unchanged integration
inventory also passed. Both comparator builds and C passed 104 smoke
cases each with matching fixture shape, result cardinality, access path,
fallback, cache counters and tracked peaks. All 474 target feature lists
and compiler profiles matched. Full workspace tests are reserved for
the final crate-pass qualification.

```sh
cargo build --locked -p cassie-sql -p cassie-bench-support
cargo test --locked -p cassie-sql -p cassie-bench-support
cargo test --locked -p cassie-e2e --test sql_queries --test parser_types -- \
  should_truncate_utf8_quoted_identifiers_at_postgres_byte_limit \
  should_decode_default_unicode_escape_in_quoted_identifier \
  should_project_a_quoted_identifier_as_the_column_value \
  should_parse_quoted_qualified_identifiers_as_column_paths \
  should_bind_a_parameter_against_a_quoted_indexed_column \
  should_preserve_quoted_alias_identity_labels \
  should_preserve_quoted_physical_fields_in_alias_indexed_projection \
  should_preserve_quoted_alias_namespace_ownership \
  should_reject_incomplete_dollar_quotes_given_unmatched_delimiters_when_parsing_a_literal
cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic
cargo fmt --all -- --check
cntryl-tools validate-tests -f crates/cassie-sql/src/parser/lexical.rs
cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- check
cargo bench --locked -p cassie-sql -p cassie-e2e \
  --bench tier1_hotpath_sql --bench tier2_subsystem_parser \
  --bench tier3_system_generated_sources --no-run --message-format=json-render-diagnostics
```

Run each staged executable with `--bench`, `STRESS_PROFILE` set to
`smoke` or `default`, and `CASSIE_STORAGE_MODE=memory`. For Tier 3
also set `CASSIE_BENCH_DEPLOYMENT_PROFILE_ID=local-dev-fallback-100k`.
Raw artifacts, command receipts and the processor profile are retained
locally under `target/assembly-line/sql-pass`.
