# Embeddings benchmark evidence

The [coverage audit](../../benchmark-coverage.md#embeddings-audit)
maps deterministic generation, provider batching, request controls and
response validation to their production callers. Two inherited workloads
cover a short-text query and a 32-document batch, both at 768 dimensions.

## Build comparison

The original comparator A `117e2f6c` restores the production local
provider code from `3d764419` and retains the compatibility probes.
B `a15d8642` uses the change from `46ba6fa4` that reuses the input prefix
across digest blocks through the same library. C `db2edd7b` emits local
coordinates in full groups with one final group limited to the remaining
dimensions. The builds use the same fixtures, compiler settings,
accepted upstream crates and published Midge dependency.

Measurements use an Apple M5 Pro on macOS arm64 and Rust 1.100.0. Run
pairs alternate order at matched executable paths. Median changes
are medians of within-pair changes. The p95 summarizes five measured
sample-average latencies per completed unit. Peak query memory denotes
accounted request memory. Process RSS is a separate high-water mark and
can include earlier workloads in the same process. The CSVs retain both
observations where the runner reports them.

## Fixture contracts

Local kernels vary input size, UTF-8, output dimensions, domain and
interruption entry point. The eight new local kernels and three new
local batches compare every coordinate to an independent one-shot
reference. The inherited query checks dimensions and unit length. The
inherited batch verifies document order and domain separation and
compares each result to a document embedded separately. The new batch
cases cover mixed small documents, larger documents and admitted
controlled batches. Pre-canceled and expired requests have semantic
checks outside performance timing.

The six remote implementations run against deterministic listeners
bound to loopback. The fixture checks request options, document order,
chunk boundaries and every returned coordinate before timing.
Remote batch rates count documents, while query and rejection rates
count requests. Counters check that the mock served the expected number
of requests and controlled workers retired. The response cases exercise a
large body, early declared-length refusal, streamed-size refusal, error
excerpt formatting and indexed-response validation. The measurements
include Cassie's request controls, serialization, network loopback and
decoding. The mocks supply fixed provider results.

The embedded workload measures source-derived SQL UPDATE with a
returning vector on a 100,000-row in-memory table. Each measured operation
targets one row. Untimed transaction setup and rollback keep the
original population stationary. The runner checks returned shape, keyed
lookup, peak request memory, cache and fallback counters and session
cleanup. A disposable preflight checks exact independently expected
coordinates and verifies rollback before the measured query runs.

## Original optimization

The [default survey](baseline.csv) covered 28 scenarios per build, with
nine kernels, 17 subsystem cases and two embedded updates. The OpenAI
9-document, 1,536-dimension batch was noisy on both builds. A fresh six-pair
repeat still had noisy timing, with a paired median +1.79% and p95 +0.59%.
Its request and vector assertions passed. [Survey controls](survey-controls.csv)

The [original comparison](original.csv) covered 15 local and embedded
scenarios, all acceptable in all six pairs. Reuse of the input prefix is
retained. The largest gains occur when each generated vector requires
many outputs from a long input. The one-value and eight-value query
cases moved less than 1% at the paired median.

| Workload | A median | B median | Median change | p95 change |
| --- | ---: | ---: | ---: | ---: |
| Inherited short query, 768 dimensions | 4.346 µs | 3.919 µs | −9.82% | −9.87% |
| Medium query, 768 dimensions | 16.173 µs | 2.470 µs | −84.73% | −84.52% |
| Long query, 1,536 dimensions | 227.022 µs | 6.075 µs | −97.33% | −97.31% |
| Long batch, per document | 108.386 µs | 5.355 µs | −95.07% | −94.92% |
| Embedded short source update | 257.581 µs | 253.396 µs | −1.51% | −1.41% |
| Embedded long source update | 373.066 µs | 256.856 µs | −31.22% | −31.16% |

## Coordinate construction candidate

The five-second stack samples attributed 1,432 top frames to local
`derive_embedding` for the eight-value query, 1,316 for the long
1,536-dimensional query and 780 for the long 64-document batch. The
large remote mock had 1,465 frames in decimal parsing alongside
transport and worker wait frames. Local coordinate construction offered
a narrower candidate with direct isolated, batch and embedded coverage.

Jev selected full coordinate groups with probability 0.72. Its 0.60
boundary lead called for exact output comparisons for complete and
partial groups, both domains, and relevant UTF-8 byte lengths. An
independent grouping model matched the old output order and group count
at every dimension from 1 through 1,536. The source change preserves
the digest input, coordinate conversion and normalization order. The
[preregistered goals](../../benchmark-coverage.md#embeddings-optimization-targets)
were calculated from B before this implementation.

The test-first commit `adb8ba56` expanded the previous 17-dimensional
coverage to 98 exact-bit combinations of domain, dimensions and message
lengths. These equivalence checks passed on C. Integrated review used an
independent model that matched 132,980 coordinate bits, including the prior
17-dimensional examples, and verified the group arithmetic at 32-, 63-
and 64-bit dimension boundaries.

## Candidate measurements

The [B to C comparison](candidate.csv) covers 28 cases over six pairs.
All 13 local generation cases were faster in all six pairs. Nine met the
decision threshold for a repeatable gain. C missed the four absolute goals
in this main comparison. The long query cleared its 8% paired reduction
and finished 0.035 µs above the absolute goal.

| Workload | B median | C median | Paired median change | p95 change | Absolute goal |
| --- | ---: | ---: | ---: | ---: | ---: |
| One digest group, 8 dimensions | 47.728 ns | 45.117 ns | −5.71% | −5.75% | 43.409 ns |
| Medium query, 768 dimensions | 2.475 µs | 2.406 µs | −2.93% | −4.00% | 2.223 µs |
| Long query, 1,536 dimensions | 6.132 µs | 5.623 µs | −8.06% | −8.65% | 5.589 µs |
| Long document batch, per document | 5.356 µs | 5.135 µs | −4.08% | −4.34% | 5.087 µs |

The [six-pair target repeat](target-controls.csv) put the long query
at 5.590 µs with an 8.42% paired reduction. Its median was 1.44 ns
above the absolute goal. The single-digest and medium cases improved
4.95% and 4.62%, and the long batch improved 3.64%. All four were faster
in six pairs each and remained above their absolute goals.

The inherited query improved 7.15% and the inherited batch improved
5.17%. The 384-dimensional document call improved 8.86%, and the
mixed 17-dimensional batch improved 8.75%. The short and long embedded
statements moved −0.59% and −0.42%, respectively, with four faster
pairs each. They retained identical query-memory peaks, output and
fallback and cache-hit observations.

The OpenAI batch had four noisy summaries per side in the main
comparison. Its own [repeat](candidate-controls.csv) remained noisy on
both builds and measured +1.69% at the median and +2.53% at p95. The
adapter's request and response oracles passed.

The follow-up stack sample placed part of the 768-dimensional cost in
the normalization sum and divide loops. The compiled loops already
use vector multiplications and divisions with the original scalar add
order. Fusion would still require the same ordered additions. Jev's
follow-up gave 0.50 to retaining C, 0.47 to trying a fused sum and 0.03
to caching the model and domain prefix. Keep the measured group
work and leave normalization to a future measured change.

## Final comparison with the original implementation

The [A to C comparison](final.csv) reran 15 cases in six alternating
pairs. The long embedded update improved in all six pairs. The short
update changed −1.18% at the paired median and −1.17% at p95. Results
and query peaks matched. In the long update, the median process RSS was
214.90 MiB on A and 214.20 MiB on C.

| Workload | A median | C median | Median change | p95 change |
| --- | ---: | ---: | ---: | ---: |
| Inherited query, 768 dimensions | 4.372 µs | 3.656 µs | −16.37% | −16.20% |
| Long query, 1,536 dimensions | 229.017 µs | 5.592 µs | −97.56% | −97.55% |
| Long batch, per document | 109.265 µs | 5.179 µs | −95.26% | −95.23% |
| Embedded short source update | 255.693 µs | 254.766 µs | −1.18% | −1.17% |
| Embedded long source update | 378.195 µs | 257.641 µs | −31.93% | −32.03% |

The long embedded update went from about 2,640 to 3,880 statements/s.
The [fresh mixed-batch control](final-controls.csv) confirmed the
17-dimensional gain at 39.05% after one noisy C summary in the main
comparison. The final branch retains both local optimizations. The
unmet targets and the remote timing variability remain in the records.

## Validation

B and C each passed 133 focused tests, covering 12 embeddings and 12
benchmark-support unit tests, 99 provider and vector-write integration
tests, and 10 serialized provider-control tests. The first B pass exposed
three Clippy findings in the benchmark fixture. After repair, strict
workspace Clippy, Cargo formatting, registry and inventory checks passed.
C also passed all three test-policy checks in the revised provider module.

All three builds compiled optimized benchmark executables. Their 474 target
profiles, features and all 28 smoke workload records matched. The two
embedded updates returned one row apiece and used 186,391 and 190,801 bytes
of peak tracked query memory for the short and long cases, respectively.
Both recorded zero result-cache hits and fallbacks. Their observed paths
used one keyed lookup per update and zero full scans.

```sh
cargo build --locked -p cassie-embeddings -p cassie-bench-support
cargo test --locked -p cassie-embeddings -p cassie-bench-support
cargo test --locked -p cassie-e2e --test vector_embeddings -- embedding_workloads:: embedding_local:: embedding_response_limits:: embedding_self_hosted:: embedding_validation:: openai_provider:: vector_write_path:: vector_source_column_lifecycle::
cargo test --locked -p cassie-e2e --test configuration_isolated -- embedding_provider_controls:: --test-threads=1
cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic
cargo fmt --all -- --check
cntryl-tools validate-tests -f crates/cassie-embeddings/src/local/provider.rs
cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- check
cargo bench --locked -p cassie-embeddings -p cassie-e2e --bench tier1_hotpath_local_embedding --bench tier2_subsystem_local_embeddings --bench tier3_system_query --no-run --message-format=json-render-diagnostics
```
