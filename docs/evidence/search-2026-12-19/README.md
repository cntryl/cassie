# Search benchmark evidence

The [search audit](../../benchmark-coverage.md#search-audit) maps the measured
operations to their production callers. Benchmark and optimization changes
have separate commits on [PR #1952](https://github.com/cntryl/cassie/pull/1952).

## Build and fixtures

A restores the original default tokenizer from `3d764419` while retaining
the current tests. B uses the cached default analyzer from `46ba6fa4`.
The exact revisions were A `4d5bf215` and B `ed9f951c`. Previously
accepted code, 475 release compiler target profiles and feature sets,
Midge 0.11.2, workload parameters, result oracles and operation units
match. Measurements ran with Rust 1.100.0 on an Apple M5 Pro under
macOS 27.3.

Each timing decision uses six alternating pairs at the same executable
path. The paired median expresses the median of the within-pair changes.
The p95 refers to per-operation sample averages. RSS is the process
high-water mark. Where available, separately reported query memory uses
request accounting rather than a process estimate.

## Coverage

The primary suite has 23 Tier 1 kernels, 13 Tier 2 subsystem cases and
two Tier 3 queries. Of these, 35 are new. The additional plain full-text
control belongs to the existing embedded runner. The search audit records
where the storage adapter, execution plan, resource controls, and larger
Tier 5 ingestion and retrieval curves take ownership.

The inherited text kernel counts 256 analyzed texts and the BM25 kernel
counts 256 scores of eight terms each. The in-memory posting union counts
1,048,576 candidate IDs from 512 unions. The embedded plain full-text
control keeps its existing local-storage fixture and verifies posting
reads with no search fallback.

The new embedded cases use the same deterministic 100,000-row Midge
memory fixture. A separate 1,024-row instance verifies exact scores and
results before timing. Ranked retrieval matches a phrase with a
stop-word gap and prefix, excludes drafts and checks snippets. A computed
row expression scores duplicate query terms after a scalar index
restricts the input. The scalar observation counts the 32 index rows
separately from search retrieval candidates. Result caching is disabled
and active queries and their accounted memory must retire. The ranked
query processes 32 candidates, reads three posting blocks, fetches and
returns eight rows, and peaks at 33,383 accounted bytes. The computed
score returns 32 rows from one scalar seek and peaks at 135,638 bytes.
The collector's generic retrieval counters are zero for this scalar query.
A separate index metric verifies all 32 scope rows. Both report zero
fallbacks and zero result-cache hits.

## Original comparison

The [survey](baseline.csv) and [six alternating pairs](original.csv)
cover all primary scenarios. Caching the default analyzer removes four
owned configuration-string constructions per call. Its effect is
strongest on short inputs where analyzer setup was a substantial
share of the operation.

| Workload | Original A | Cached B | Paired median | Paired p95 |
| --- | ---: | ---: | ---: | ---: |
| Inherited tokenization batch, per text | 237.07 ns | 207.46 ns | −12.50% | −12.53% |
| Short ASCII | 118.52 ns | 88.42 ns | −25.23% | −24.75% |
| Long ASCII | 923.11 ns | 891.08 ns | −3.26% | −2.74% |
| Unicode tokenization | 165.95 ns | 137.02 ns | −18.28% | −18.18% |
| Stop-word-only input | 82.82 ns | 53.08 ns | −35.06% | −35.10% |
| Mixed analyzer and indexing batch, per document | 1.547 µs | 1.512 µs | −1.66% | −0.45% |
| Ranked compound query | 115.39 µs | 115.52 µs | +0.59% | +1.10% |
| Computed score query | 224.86 µs | 222.67 µs | −1.25% | −1.38% |

The [fresh-path repeats](original-controls.csv) put short ASCII at
−25.26%, long ASCII at −4.06%, and ranked SQL at −0.09% median and
+0.08% p95. The in-memory replacement control's repeat had +1.07%
median and +7.94% p95, with p95 spread from −17.36% to +19.98% and a
faster p95 in two of six pairs. The original comparison had −1.17%
p95. This index-maintenance loop bypasses the tokenizer and its
source is identical in A and B. The raw controls preserve the spread.

The prior cache remains. The ranking workload calls the configured
analyzer directly. The row expression reaches the cached wrapper,
which contributes a small share of the statement's total time. A
single [plain full-text control pair](legacy-plain.csv) on the original
local fixture measured 83.65 ms in A and 84.49 ms in B. The control
establishes legacy coverage and is too short a comparison for a timing
decision. Both new single-term BM25 cases remain diagnostic at about
3.6–4.1 ns per score. They vary inputs and accumulate every result.


## Candidate selection and targets

On the ASCII occurrence kernel, a five-second profile put 534 top
frames in `fold_with_origins` and 748 in its character append.
Positioned analysis spent more samples in token iteration, hashing
stop words and producing owned terms. The indexed SQL profile also
included engine and storage work. Jev favored the bounded ASCII
origin-map removal at 0.40 versus 0.37 for keeping the prior code.
The source assignment is independent of text length and case for
whole-ASCII input. Equal-length mixed Unicode can shift byte offsets,
so the original Unicode folding and mapping remain in use for all
other input.

The preregistered goal was at most 178.67 ns per ASCII occurrence
operation against B's 255.24 ns. Both Tier 3 workloads and the
Unicode and ordinary-tokenizer controls were guarded against a
repeatable median or p95 regression above 5%. A retained gain requires
at least five faster pairs out of six and a paired median improvement
of at least 5% and more than twice the median absolute deviation.


## Candidate comparison

C `305a487c` uses the original source byte offsets for all-ASCII
input after optional ASCII lowercasing. It skips the per-byte origin
vector. Token occurrences and snippets still share the tokenizer,
stop-word positions, stemming and synonym steps. Non-ASCII input
takes the existing whole-string Unicode fold and maps each output
byte to its exact source range.

The [candidate survey](candidate-survey.csv) covered all 38 scenarios.
The [decision pairs](candidate.csv) repeat the changed kernel and
its main controls.

| Workload | B median | C median | Paired median | Paired p95 |
| --- | ---: | ---: | ---: | ---: |
| ASCII occurrences | 252.90 ns | 133.45 ns | −47.22% | −47.38% |
| Unicode occurrences | 464.46 ns | 470.57 ns | +1.23% | −0.10% |
| Unicode matching spans | 476.53 ns | 481.84 ns | +1.84% | +1.46% |
| Mixed snippet inputs | 432.06 ns | 368.62 ns | −14.88% | −14.94% |
| Positioned analysis | 123.71 ns | 123.79 ns | +0.06% | +0.13% |
| Inherited tokenizer batch, per text | 208.26 ns | 208.62 ns | +0.09% | +0.13% |
| Ranked compound SQL | 117.48 µs | 116.40 µs | −0.39% | −0.24% |
| Computed score SQL | 224.18 µs | 226.48 µs | +1.07% | +1.16% |

All six pairs improved the ASCII occurrence kernel, with 0.30
percentage points of median absolute deviation. The 133.45 ns
median meets the 178.67 ns target. The snippet fixture includes an
ASCII miss alongside its Unicode inputs. The embedded SQL timings
remain guard results. The case observations and tracked memory
match all three builds.

### Fresh-path controls

The [candidate repeats](candidate-controls.csv) confirmed the ASCII
gain at −48.34% and the mixed snippet gain at −15.17%, each in six
of six pairs. All timing summaries for those two repeated workloads
were acceptable. Both SQL medians and paired p95 changes stayed within
1.1%. The largest remaining measured Unicode-only movement in the
fresh repeats was +1.93% at p95 for occurrences. The composed rank
control showed −5.66% on repeat after a flat primary comparison.
Its preparation and evaluation are outside the changed origin path,
so it carries no optimization credit.

The composed highlight control initially showed +5.91% median in
the mixed repeat. Its [isolated pairs](isolated-highlight.csv) moved
−1.81% median and −1.74% p95. Its timed evaluator reads prebuilt
position data. Source-origin mapping occurs outside that timed call.

The in-memory replacement control's A/B p95 still varies. Its
[isolated comparison](isolated-replacement.csv) showed −1.47% median
and +5.64% p95. Repeating with [30 samples](replacement-cadence.csv)
gave −0.72% median, +8.49% p95 and two pairs with faster p95.
The [same-binary control](replacement-same-binary.csv) ran A twice
with the same artifact hash and measured −3.85% median and −1.26%
p95, with 5.60 percentage points of median absolute deviation.
This timed loop bypasses both the tokenizer and the ASCII span path.
Disassembly shows the same number of instructions in
`index_term_counts`, relocated machine code and different register
assignments at the hash-map entry call. The exact cause of the tail
difference remains unresolved. The benchmark covers the crate's
standalone in-memory API.

The existing analyzer cache and the ASCII origin shortcut are
retained. Tokenization throughput and ASCII span construction have
local gains. Both embedded median effects stayed within the 5% guard band. These timings compare Cassie revisions on this host.

## Validation

| Check | Result |
| --- | --- |
| `cargo build --locked -p cassie-search -p cassie-bench-support` | B and C passed |
| `cargo test --locked -p cassie-search -p cassie-bench-support` | B 82 passed, C 86 passed |
| `cargo test --locked -p cassie-e2e --test search` | 191 passed on B and C |
| `cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic` | B and C passed |
| `cargo fmt --all -- --check` | B and C passed |
| `cntryl-tools validate-tests -f crates/cassie-search/src/analyzer.rs` and `cntryl-tools validate-tests -f crates/cassie-search/src/analyzer_origin_tests.rs` | C passed both touched-file checks. B added benchmark preflights |
| `cargo run --locked -q -p cassie-bench-support --bin cassie-bench -- check` | B and C passed, 82 targets |
| `cargo bench --locked -p cassie-search -p cassie-e2e --bench tier1_hotpath_search_vector --bench tier1_hotpath_bm25 --bench tier2_subsystem_search --bench tier3_system_query --no-run` | A, B and C release builds passed |

The first benchmark bundle hit two strict Clippy warnings about
unnecessary raw-string hashes. The repair preserves the exact escaped
query input bytes. Initial Tier 3 smoke runs reached both queries and
then detected a live 649-byte reservation on the fixture's final
`COUNT(*)` result. The fixture drops that result after checking row
count and before asserting the zero-memory condition. The resulting
smokes assert both fixture cleanup and request retirement. The
collector distinguishes one scalar seek from zero generic retrieval
reads in the computed-score case.

Test-first commit `f695c60f` and its test-policy rename `c5ad20a5`
authored four semantic regressions before the production change.
The production contract remains exact, so the regressions check
literal outputs. The first test run used the integrated
candidate. Independent source review
checked 20,640 ASCII cases across contexts and settings and ten
Unicode witnesses. The storage and analyzer configuration carriers
and keys retain their existing source representation.

All 38 primary smoke cases matched across A, B and C on inputs, operation
counts, result cardinality, access observations and query memory. The
four release owners matched 475 compiler target profiles and feature
sets, including dependencies. The two one-term BM25 microbenchmarks
use diagnostic timing trust. Their varied black-boxed inputs and
accumulated outputs met the harness's explicit validation criteria.
