# Storage benchmark evidence

This checkpoint covers Cassie's persisted key and row formats, column
codecs, native bounded snapshots, and the direct Midge transaction
adapter. The inventory links these operations to existing integrations
and records the behaviors qualified under their owning workloads.
[Storage audit](../../benchmark-coverage.md#storage-audit) · [PR #1952](https://github.com/cntryl/cassie/pull/1952)

## Build and fixtures

The comparison holds published Midge 0.11.2, upstream crates, dependency
features, compiler profiles and the expanded benchmarks fixed.
A `8a39ba6c` restores the two original production files from `3d764419`,
retains the current regressions and uses the same benchmark code as B.
B `2efafbf2` retains the borrowed key components and direct ALP float reconstruction
from 46ba6fa4. Measurements use the default release benchmark profile
with Rust 1.100.0 on an Apple M5 Pro under macOS 27.3.
Paired comparisons alternate executable order on matched paths.
The percentage changes are medians of the six within-pair changes. P95
uses measured samples normalized per logical operation. RSS is a process
high-water mark. Accounted query memory belongs to the request.

The suite has 36 cases, including 22 inherited storage cases, the existing
compact indexed upsert and 13 new cases. The key fixtures verify literal
framing and published one-shot bytes, including empty, ordered, binary,
and multi-component shapes. The ALP fixtures distinguish scale
eligibility, normal codec selection, typed and selected decoding, and a
plain fallback. The 144-row nullable fixture holds 129 non-NULL values
and spans a full 128-value block and a one-value tail. The native bounded
snapshot fixture verifies a held and a fresh reader around a committed
replacement and iterates exactly 256 of its 1,024 keys.

The embedded ALP cases use a 100,000-row heap table with a secondary
column index across 100 segments. The read selects 400 score values
using an integer slot predicate, with an independent oracle for exact
float bits and 23 NULLs. It visits 100,000 predicate values and 300 chunks per
statement and avoids 400 heap row fetches. The build runs normal
CREATE INDEX, visits 100,000 rows and publishes 100 ALP score chunks.
DROP runs outside the measured duration. The full rebuild, source-row,
codec and byte counters attest to the actual write; generic runtime
deltas span setup as well. Disposable preflight and separate timed
fixtures keep the attestation off the timed engines. Execution-result
cache, the secondary plan cache, and row/lane caches are disabled.

## Original comparison

The historical borrowed key framing improved all four new shapes
and the existing row-key round trip in all six comparisons.
ALP scale eligibility and encoding also improved. The full JSON
and selected ALP paths slowed down in all six pairs. The typed
numeric lane remained within the guard.
[36-case survey](baseline.csv) · [Historical paired comparison](original.csv)

| Workload | Original A | Current B | Paired median | Paired p95 |
| --- | ---: | ---: | ---: | ---: |
| Row-key round trip | 97.13 ns | 75.79 ns | −21.42% | −21.12% |
| Empty prefix | 21.04 ns | 14.78 ns | −30.14% | −29.69% |
| Row-key framing | 33.68 ns | 18.90 ns | −44.13% | −44.14% |
| Binary key framing | 31.85 ns | 20.24 ns | −36.19% | −36.23% |
| Wide prefix | 47.45 ns | 40.63 ns | −14.93% | −14.97% |
| ALP exact-hundredths scale | 81.85 ns | 66.83 ns | −18.65% | −19.21% |
| ALP encode, 1,024 values | 2.484 ms | 2.158 ms | −12.94% | −13.04% |
| ALP nullable encode | 320.064 µs | 278.921 µs | −12.96% | −14.17% |
| ALP full JSON decode | 30.345 µs | 36.156 µs | +19.14% | +19.84% |
| ALP selected nullable decode | 5.283 µs | 5.948 µs | +12.77% | +11.91% |
| Compact indexed upsert | 382.14 µs | 373.53 µs | −2.55% | −2.67% |
| ALP indexed projection | 9.396 ms | 9.604 ms | +3.31% | +2.17% |
| ALP index build | 738.59 ms | 705.45 ms | −4.01% | −3.38% |

The first fresh warm heap-lane controls were variable. Text and date
medians initially rose 12.27% and 14.95%. In six dedicated pairs with
15 samples per run, text moved −2.41% at the median and −6.52% at p95.
Date moved +0.37% and −2.58%. The nullable heap control moved +4.80%
and +2.48%. The native snapshot range's p95 rose 10.62% in the first
pairs, then moved +3.54% at p95 and +1.07% at the median in fresh pairs.
The fixture data and exact read counts matched.
[Fresh controls](original-controls.csv) · [Text repeat](original-text.csv) · [Date repeat](original-date.csv)

## Candidate selection

B's five-second nullable encode profile recorded 897 top frames
in Dragon decimal formatting and 132 in Grisu formatting. Bit
packing accounted for 858 top frames. The selected-codec profile
contained 261 top frames in float-to-decimal formatting and 112
in serde_json Number construction. The selected decoder was
doing this even for non-NULL values it later discarded.

Jev selected checked ties-to-even rounding at 0.62 and restoring
full JSON decode while avoiding masked JSON construction at 0.83.
The integer change keeps the finite and exact reconstruction checks,
all scale candidates and the same persisted tie rule. The selected
decoder fully validates the payload before consuming a dense value
for each non-NULL lane. It constructs JSON numbers only at selected
non-NULL positions. The qualification probes cover ties, signed bounds,
legacy encoded bytes, compact ordinals crossing a block boundary,
and malformed payload bytes in entirely unselected blocks.
[Preregistered targets](../../benchmark-coverage.md#storage-optimization-targets) · [Rust formatting precision](https://doc.rust-lang.org/std/fmt/index.html#precision) · [Rust ties-to-even rounding](https://doc.rust-lang.org/std/primitive.f64.html#method.round_ties_even)

Read-only review checked 38,920 rounded scale inputs, nine payload
and eligibility cases, and 148 masks. The malformed cases included
an invalid width and arithmetic overflow in a block with no selected
positions. The exact source tests cover the same contracts on the
Rust decoder and retain the prior cross-architecture codec tests.

## Candidate results

C `442800ac` met all six preregistered goals. Exact-hundredths
scale checks, nullable ALP encode, selected decoding, the indexed
projection and full index creation each improved in all six B/C
pairs. The separate A/C comparison confirmed that full JSON
decoding also beat its original baseline in every pair.
[Paired candidate results](candidate.csv) · [Default survey](candidate-survey.csv) · [Full decode versus A](full-decode.csv)

| Workload | Current B | Final C | Paired median | Paired p95 |
| --- | ---: | ---: | ---: | ---: |
| Exact-hundredths scale | 66.050 ns | 6.951 ns | −89.51% | −89.48% |
| Scale boundaries | 71.741 ns | 9.523 ns | −86.68% | −86.57% |
| ALP encode, 1,024 values | 2.105 ms | 0.659 ms | −68.81% | −68.87% |
| Nullable ALP chunk encode | 270.660 µs | 96.130 µs | −64.34% | −63.73% |
| Selected nullable ALP chunk decode | 5.853 µs | 0.976 µs | −83.29% | −83.40% |
| Full ALP JSON decode | 35.580 µs | 26.779 µs | −24.87% | −24.82% |
| Typed nullable ALP decode | 469.185 ns | 470.952 ns | +0.33% | +0.27% |
| Plain fallback chunk encode | 6.050 µs | 6.037 µs | +0.03% | −0.27% |
| Indexed ALP projection | 9.560 ms | 6.741 ms | −29.14% | −29.22% |
| ALP index build | 697.453 ms | 597.807 ms | −14.30% | −14.13% |
| Compact indexed upsert | 371.426 µs | 372.321 µs | +0.26% | +0.01% |

| Workload | Original A | Final C | Paired median | Paired p95 |
| --- | ---: | ---: | ---: | ---: |
| Full ALP JSON decode | 29.702 µs | 26.820 µs | −8.75% | −7.26% |

The typed decoder, plain fallback, native snapshot range, point
lookup and compact upsert stayed within the paired guard. The
100,000-row projection avoided 400 heap row fetches per query,
and CREATE INDEX published 100 ALP score chunks. Their exact
work counters and accounted query memory matched across builds.

Fresh six-pair controls with 15 samples per run resolved the
survey increases in empty-prefix p95, warm text p95 and the
wide one-field heap lane. Their medians moved −1.72%, −0.70%
and −2.10%. The warm text p95 moved +3.24%, and the other two
fell by 1.32% and 1.08%. The native snapshot range moved −2.21%
at the median and −0.72% at p95 in these repeats.
[Candidate controls](candidate-control-survey.csv)

## Qualification

The candidate passed 1,269 focused tests, including five new codec
regressions. Their assertions were authored before implementation.
The focused tests cover storage, the benchmark runner, analytics,
columnar SQL, storage indexes and signed float time-series
partitions. The earlier fixture-only Clippy diagnostic concerned
named-field order and was corrected before either timed build.

```sh
cargo build --locked -p cassie-storage -p cassie-bench-support
cargo test --locked -p cassie-storage -p cassie-bench-support
cargo test --locked -p cassie-e2e --test storage_indexes --test analytics --test columnar_surface --test time_series_float_partitions
cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic
cargo fmt --all -- --check
cntryl-tools validate-tests -f crates/cassie-storage/src/column_batch_format_v1/alp.rs
cntryl-tools validate-tests -f crates/cassie-storage/src/column_batch_format_v1/selected.rs
cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- check
cargo bench --locked -p cassie-storage -p cassie-e2e --bench tier1_hotpath_keys --bench tier1_hotpath_row_codec --bench tier2_subsystem_storage --bench tier3_system_query --no-run --message-format=json-render-diagnostics
```

All 475 compiler target profiles and 36 smoke cases matched across
A, B and C. The accounted query peaks were 733,435 bytes for the
indexed projection, 492 bytes for index creation and 8,927 bytes
for the compact upsert. Each of those peaks matched across the three
builds. The embedded assertions verified the rows, chunks, generation,
no fallback, and zero execution-result cache hits. The 100 score chunks
occupied 168,334 encoded bytes, and the index published 2,485,534
encoded bytes across both fields and row IDs on all three builds. Test validation
covered both modified codec modules. The registry reported 82 owners.
