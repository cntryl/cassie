# DDL benchmark evidence

The [coverage matrix](../../benchmark-coverage.md#ddl-audit) maps
constraint planning, name generation, dependency checks and stored
SQL rewriting to their production callers. This pass covers 35 Tier 1
kernels, 28 Tier 2 cases and two embedded statements. The two inherited
cases measure an unnamed composite key and explicit UNIQUE constraint drops.

## Measurement boundaries

The paired builds hold the accepted upstream crates and recorded
compiler profiles and features in common. A `6e4a3d76` restores the
production constraint lifecycle implementation from `3d764419`, with the
current unit tests. B `4ecc9585` uses the earlier name-assignment and
suffix changes from `46ba6fa4`. C `8da9fd9a` contains the matcher chosen
after the baseline measurements and stack samples. All three builds
use the same benchmark and fixture source.

Each decision comparison uses six alternating build pairs at the same
executable path. Median change is the median of the within-pair changes.
The p95 is calculated from the five measured sample-average latencies
per completed unit. Throughput and tracked request peak are reported
separately from the process RSS high-water mark, which may include other
cases measured in the same process.

Tier 1 calls public DDL helpers with prebuilt variants. The old primary
key kernel includes clearing the assigned names to reuse the fixture.
Owned drop plans include the input clone where the production planner
consumes catalog declarations. Tier 2 counts complete workflows or
operations according to the declared unit. Setup and exact result
oracles are outside the timed boundary unless construction is part of
the measured operation.

Tier 3 shares one in-memory Cassie table with 100,000 actual rows and 33
stored NOT NULL declarations, 32 with defaults. The existing index-free
native bulk loader seeds 1,000 rows per batch, with all 34 field values
present. The fixture checks the first and last stored rows and the SQL
row count. Both statements use `IF EXISTS` and return `ALTER TABLE`
with zero rows. `absent_target` has a different suffix from every
generated kind. `absent_unique` has a generated kind suffix and no
matching table or field. The benchmark verifies the complete constraint
set, unchanged index state and row count, then checks zero cache hits,
retired query memory and an idle session. A separate two-row SQL
preflight verifies generated composite primary-key names, column order,
original NOT NULL ownership and index cleanup. This preserves evidence
for the public ALTER path even though storage backfill dominates the
cost of a composite key build on a large table.

The first embedded smoke run encountered a deadline while loading data
through COPY. The native loader then reached the default Midge memory
limit. The final fixture uses the typed 2 GiB native budget and 512 MiB
memtable settings from the embedded graph benchmarks and checks the
effective settings in both artifacts. The 128 MiB query budget and
statement deadlines stayed the same. The optimized Tier 1 and Tier 2
executables changed after the shared registry update. The final survey
and decision pairs use the refrozen benchmark sources on all sides.

## Original optimization

The [default survey](baseline.csv) covered 65 cases per build on an Apple
M5 Pro with macOS arm64 and Rust 1.100.0. All B results were acceptable.
A produced three noisy observations in the survey (index sort eligibility,
the 128-declaration index-in-use case and 16 enum labels). The decision
pairs evaluate affected paths independently. The fresh controls resolved
the enum result. Index sort eligibility had three faster pairs out of six
and 22.28 percentage points of median absolute deviation. The
index-in-use survey control repeat had noisy timing on both sides and small paired median
and p95 movements. The original six-pair decision run measured that case
with acceptable quality. [Survey controls](survey-controls.csv)

All 23 cases in the [original comparison](original.csv) were acceptable
in all six pairs. The named-first and named-last key cases improved 26.53%
and 17.76%. The inherited unnamed pair improved 8.89%. The wide interleaved
case improved 4.44%, below the established effect threshold. The singleton
case rose from 2.18 ns to 2.55 ns, a 0.37 ns increase, with six slower pairs.
The fresh singleton control also showed six slower pairs, with a change
from 2.14 ns to 2.40 ns. The assignment runs once per set of added key
members. Retain the earlier assignment optimization for its measured
composite-key gains and record the sub-nanosecond singleton cost.
[Fresh singleton control](original-controls.csv)

The existing suffix check improved the five isolated drop cases by
53.44–91.50%. Across the embedded table, a wrong-suffix miss improved
28.44% and a same-suffix miss improved 21.12%. Throughput rose from about
14,600 statements/s to 20,600 and 18,500 statements/s, respectively. Both
cases returned `ALTER TABLE` with zero rows and showed 435 bytes of tracked
peak query memory, zero cache hits, zero fallback and zero storage reads.

## Generated-name candidate

The stack samples used the intermediate B executable with the same DDL
source and Tier 2 scenarios as the final B build. They recorded 441 and
424 top frames in `split_identifier_path` on the 128-field generated drop
and same-suffix miss. The same samples recorded 150 and 157 frames in
`constraint_name_matches`. The broader survey also found the stored-view
tokenizer and enum duplicate scan. Five-second samples recorded 393 top
frames in tokenization for 64 bound views and 2,456 in `memcmp` for 128
enum labels. Those paths remain documented for future work.

Jev selected the constraint matcher with probability 0.99. The 0.71
compatibility lead prompted explicit quoted and malformed table tests,
non-ASCII spelling and ASCII folding, exact delimiters, each generated
kind, explicit alias precedence and inactive declaration behavior. A
separate 46,464-case comparison matched legacy formatted strings against
segmented comparisons. The four public planner regressions were authored
at `bd3eee8e` before the optimization. The integrated review independently
matched 549,504 comparisons, including cases for its byte-boundary (0.63)
and index-priority (0.32) findings. The planner index and mutation paths
retain their original priority after substituting the new comparison.
These are equivalence probes with observed passing results on C.

The [preregistered targets](../../benchmark-coverage.md#ddl-optimization-targets)
were calculated from the completed six-pair baseline before production
implementation. The fast suffix rejection stays in place. The focused
candidate compares one requested kind and one borrowed field value,
computing the canonical local table name once when a generated match
needs it. Column metadata, exact errors and index priority continue to use
the original planning rules.

## Candidate measurements

The [B to C comparison](candidate.csv) covers 43 cases. All four
preregistered targets passed at their absolute latency goals. Each
target improved in all six pairs. The assigned workload unit is one
planner call in Tier 1, one complete constraint lifecycle in Tier 2
and one SQL statement in Tier 3.

| Workload | B median | C median | Median change | p95 change | Throughput change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Isolated same-suffix miss | 1.442 µs | 0.235 µs | −83.77% | −83.76% | +516.17% |
| Generated drop, 128 fields | 33.684 µs | 8.519 µs | −74.75% | −75.18% | +296.09% |
| Same-suffix miss, 128 fields | 32.762 µs | 7.560 µs | −77.10% | −77.47% | +336.86% |
| Embedded same-suffix miss, 100,000 rows | 52.522 µs | 47.520 µs | −9.97% | −9.91% | +11.07% |
| Embedded wrong-suffix control, 100,000 rows | 48.032 µs | 47.396 µs | −1.17% | −1.26% | +1.18% |

The embedded same-suffix throughput rose from about 19,000 to 21,000
statements/s. The query peak remained 435 bytes, with zero cache hits,
fallbacks or storage reads on both embedded cases. Median process RSS for
the same-suffix case was 212.6 MiB on B and 212.8 MiB on C. The wrong-suffix
embedded change stayed inside the decision threshold.

The [fresh grouped controls](candidate-controls.csv) retimed ten cases
whose initial run had a latency increase or a noisy summary. The
8-view schema case was 21.95% slower on that grouped repeat. Its own
[isolated repeat](schema-isolated.csv) showed +0.68% median and +0.29%
p95, with acceptable quality and three faster pairs. In the grouped
repeat, the partial-index rejection showed +5.51% median and +8.10%
p95. Its [isolated repeat](attachment-isolated.csv) showed +3.60%
median and +1.96% p95, with noisy timing on both sides and a median
absolute deviation larger than the median movement. These remain
reported controls with exact result validation. The isolated partial-index
timing remains inconclusive.

The [other isolated controls](remaining-controls.csv) measured +0.91%
median and +3.59% p95 for a backing index in use, +1.16% and +0.38% for the
small attachment, and −3.19% and −5.60% for the early foreign-key match.
Index-in-use timing was noisy on both sides. The grouped slowdowns
exceeded the isolated movements, so the paired artifacts retain both
the grouped and isolated measurements.

## Final comparison with the original implementation

The [A to C comparison](final.csv) used a fresh set of six alternating
pairs on the 23 paths selected for the original optimization. Both
embedded cases improved in all six pairs. The subsystem generated drop
and same-suffix miss improved 91.05% and 92.32%. The inherited explicit
drop plan improved 68.96% and the unnamed key assignment improved 9.59%.

| Embedded statement, 100,000 rows | A median | C median | Median change | p95 change | Throughput change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Wrong-suffix miss | 67.668 µs | 46.964 µs | −30.37% | −30.12% | +43.62% |
| Same-suffix miss | 66.937 µs | 47.022 µs | −29.20% | −29.37% | +41.24% |

The four index attachment and rejection medians rose 13.89–16.26% in
the initial A to C group, with two noisy A summaries for the small
attachment. The [fresh A to C controls](final-controls.csv) placed all
four cases within 2.42% of the original p95 on the slower side. The
singleton increased 17.14% in the initial group, from 2.15 ns to 2.51 ns.
The fresh control showed a 0.24 ns increase, from 2.17 ns to 2.41 ns.
Keep the composite-key assignment change and the generated-name matcher
for drop planning.

## Validation

The B build passed the locked focused build and 185 tests. All three
builds compiled the optimized benchmark targets. C passed 188 tests,
including 47 DDL and 12 benchmark-support unit
tests, 108 mutation guards and 21 catalog and rewrite guards. Strict
workspace Clippy, Cargo formatting, all 22 test policy checks in the
touched test module, the 82-target registry check, integration inventory
and diff checks passed. The 474 compiled target profiles and all 65 smoke
cases matched across A, B and C.

```sh
cargo build --locked -p cassie-ddl -p cassie-bench-support
cargo test --locked -p cassie-ddl -p cassie-bench-support
cargo test --locked -p cassie-e2e --test sql_mutations -- composite_unique_constraints:: foreign_key_ddl_lifecycle:: postgresql18_transactional_ddl:: unique_ddl_reservations::
cargo test --locked -p cassie-e2e --test catalog_security -- search_path_resolution:: schema_view_rewrite::
cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic
cargo fmt --all -- --check
cntryl-tools validate-tests -f crates/cassie-ddl/src/constraint_lifecycle/tests.rs
cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- check
cargo bench --locked -p cassie-ddl -p cassie-e2e --bench tier1_hotpath_ddl --bench tier2_subsystem_ddl --bench tier3_system_query --no-run --message-format=json-render-diagnostics
```
