# Mutation benchmark evidence

This checkpoint covers INSERT payloads, EXCLUDED values, conflict
dispositions, keyed predicates, identity and source admission, array
assignments, and referential and truncate decisions. The audit
identifies engine and storage responsibilities and the associated
integration evidence. [Coverage audit](../../benchmark-coverage.md#mutations-audit) · [PR #1952](https://github.com/cntryl/cassie/pull/1952)

## Build and fixtures

A `af2fb88f` restores the production `insert_payload.rs` at `3d764419`
and retains the current regression tests. B `0d8be8f6` keeps the
change from `46ba6fa4`.
Previously accepted crates, published Midge 0.11.2, identical fixtures
and release compiler settings stay fixed. Measurements ran with Rust
1.100.0 on an Apple M5 Pro under macOS 27.3.

Six alternating pairs at matched executable paths carry the timing
decisions. Percent changes are medians of the within-pair changes.
P95 describes sample-average latency per logical operation. Process
RSS is a high-water mark. Tracked query memory and path observations
describe the measured operation.

## Coverage

The 27-case suite adds 11 Tier 1 kernels, 12 Tier 2 subsystems and
two embedded upserts. The inherited conflict case exercises 65,536
classifications. The inherited payload batch builds 4,096 rows per
sample in 32 invocations of 128 rows. It measures only successful
encodings across three fields. New isolated failure rows and
dense and sparse EXCLUDED maps exercise the historical production
delta. The composed pipeline exercises defaults, explicit SQL NULL
and typed values in the same statement-local row.

Tier 2 also covers source width and identity policy, ordered
equality extraction and typed name lookup, array updates, cyclic
TRUNCATE expansion, and real reverse foreign-key witness capture
and recheck. Witness probes exercise cancellation, charged memory
and release. The crate coverage matrix traces the existing SQL
guards for staged writes, FK actions, keyed UPDATE and DELETE,
array-aware RETURNING, and TRUNCATE. The adjacent replay durability
measurements cover bulk INSERT plus checkpoint UPDATE and COMMIT.

The embedded cases use separate 100,000-row Midge memory fixtures.
The compact table has six fields and a five-column proposal. The
wide table has 54 fields and a 45-column proposal. Each statement
updates one reserved row and returns one typed row, alternating
equal-width values. The independent preflight checks exact native
unique-reservation ownership, default and explicit JSON SQL NULL
behavior, a quoted dotted name, and typed values. The 12-row
preflight also verifies the exact 12-row post-commit storage
verification scan per statement. The measured 100,000-row fixture
checks generation increments, exact row identity and postimage, and
zero native scan entries, relational full-table scans and cache hits.
The native scan counter measures cursor entries. Reservation and
row point reads use the Midge transaction API.

## Original comparison

The earlier patch defers allocating a field name until its encoder
succeeds. It builds EXCLUDED keys directly from stored spelling
without constructing an identifier path for each field. All three
EXCLUDED shapes and all three composed sizes improved in all six
pairs. Early encoder failures also improved in each pair. Successful
mixed payloads moved +1.18% at the median, and late errors moved
−1.30%. [Survey](baseline.csv) · [Six-pair baseline comparison](original.csv)

| Workload | Original A | Current B | Paired median | Paired p95 |
| --- | ---: | ---: | ---: | ---: |
| Early encoder failure | 70.90 ns | 62.08 ns | −12.44% | −12.31% |
| EXCLUDED, eight fields | 1.491 µs | 1.126 µs | −24.45% | −24.22% |
| EXCLUDED, 64 fields and dense inputs | 11.39 µs | 8.94 µs | −20.95% | −20.00% |
| EXCLUDED, 64 fields and sparse inputs | 9.13 µs | 6.75 µs | −26.07% | −25.68% |
| Eight-row payload and EXCLUDED, per row | 2.678 µs | 2.148 µs | −18.93% | −17.90% |
| Wide dense payload and EXCLUDED, per row | 36.19 µs | 31.59 µs | −13.07% | −12.91% |
| Wide sparse payload and EXCLUDED, per row | 21.84 µs | 17.05 µs | −21.91% | −21.63% |
| Compact indexed upsert | 374.27 µs | 376.68 µs | +0.44% | −0.16% |
| Wide indexed upsert | 1.411 ms | 1.403 ms | −0.62% | +0.36% |

The inherited successful payload batch moved −6.70% in the first
pairs with a 5.28-point median absolute deviation. Its fresh pairs
moved +4.19% at the median and −0.65% at p95. The first fresh
compact SQL pairs varied widely and moved +7.65% at the median.
A second, compact-only repeat gave +0.11% at the median and
−1.15% at p95, with acceptable quality on all runs. The wide
fresh pairs moved +0.97% and +0.88%. Further focused pairs
resolved the survey's small identity and wide array increases.
[First fresh controls](original-controls.csv) · [Focused repeat](original-focused.csv)

## Candidate selection

Five-second B profiles recorded 110 top frames in hash-table
rehashing for the dense EXCLUDED kernel, 161 for sparse, and 74 for
the composed dense rows. Field-name comparisons and canonicalization
remain measurable. Jev selected pre-sizing from the supplied JSON
object's key count at 0.88. The proposed keys establish a lower
bound on distinct output entries, with omitted schema fields
possibly adding more. The caller already reserves memory for the
output entries. This change keeps both loops, their callback order,
canonical name handling and first matching declared type.
[Preregistered targets](../../benchmark-coverage.md#mutations-optimization-targets)

## Candidate comparison

C `197d3730` sizes the result map from the supplied object's key
count. It preserves the existing insertion order of the two loops
and the exact qualified names, matching types, and decoded values.
The three local targets were met. The dense and eight-field
kernels, dense composition and eight-row composition improved in
all six pairs beyond the acceptance threshold.
[Paired candidate results](candidate.csv) · [Default survey](candidate-survey.csv)

| Workload | Current B | Final C | Paired median | Paired p95 |
| --- | ---: | ---: | ---: | ---: |
| EXCLUDED, eight fields | 1.132 µs | 0.958 µs | −15.35% | −15.18% |
| EXCLUDED, 64 dense fields | 8.865 µs | 7.461 µs | −15.36% | −14.12% |
| EXCLUDED, 64 sparse fields | 6.735 µs | 6.429 µs | −4.55% | −3.38% |
| Eight-row payload and EXCLUDED, per row | 2.163 µs | 2.050 µs | −5.69% | −5.89% |
| Wide dense payload and EXCLUDED, per row | 31.717 µs | 28.627 µs | −9.67% | −9.23% |
| Wide sparse payload and EXCLUDED, per row | 17.294 µs | 16.548 µs | −4.62% | −4.64% |

The sparse cases moved in the same direction in all six pairs.
Their changes stayed within the 5% minimum gain threshold.
Successful payload construction and both encoder diagnostics
stayed within the paired guard.

| Embedded workload | Current B | Final C | Paired median | Paired p95 |
| --- | ---: | ---: | ---: | ---: |
| Compact indexed upsert, 100,000 rows | 373.502 µs | 370.544 µs | −0.72% | −0.37% |
| Wide indexed upsert, 100,000 rows | 1.395 ms | 1.376 ms | −1.49% | −0.89% |

Both upserts stayed within the 5% guard and preserved the exact
write, lookup, result, and memory observations. The fresh keyed
predicate, array element, identity, and TRUNCATE controls stayed
within the guard. An initial 12-table reference-proof repeat
showed +1.39% at the median and +6.64% at p95, with a 6.24-point
median absolute deviation. A focused six-pair repeat measured
−3.60% at the median and −3.26% at p95. The four-table control
moved +3.52% at the median and +0.91% at p95.
[Fresh controls](candidate-controls.csv) · [Focused reference-proof pairs](composed-controls.csv)

## Qualification

The ordered local gate passed 980 focused tests including the
three new EXCLUDED regressions, strict workspace Clippy, formatting,
test-file policy, registry and diff checks. The focused tests and
fixture assertions were authored before their corresponding changes.
Preliminary A and B smoke runs exposed two fixture expectation
errors. The array check now preserves untyped JSON scalar carriers.
The embedded checks verify the exact 12-entry post-commit scan at
preflight size and the zero native scan entries at measured size.

```sh
cargo build --locked -p cassie-mutations -p cassie-bench-support
cargo test --locked -p cassie-mutations -p cassie-bench-support
cargo test --locked -p cassie-e2e --test sql_mutations --test relational_qualification
cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic
cargo fmt --all -- --check
cntryl-tools validate-tests -f crates/cassie-mutations/src/tests.rs
cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- check
cargo bench --locked -p cassie-mutations -p cassie-e2e --bench tier1_hotpath_mutations --bench tier2_subsystem_mutations --bench tier3_system_query --no-run --message-format=json-render-diagnostics
```

All 474 compiler target profiles and 27 smoke contracts match
across A, B and C. The compact and wide upserts peaked at 8,927
and 53,532 accounted bytes, respectively. Their timed limit was
16 MiB inside a 128 MiB request budget. The 4-table and 12-table
reverse-reference proofs report 28,036 and 100,356 accounted bytes.
Every upsert updated one source row and returned
one row. The timed fixture retained its native unique reservation,
zero native scan entries, zero full-table scan deltas, and zero
result-cache hits.
