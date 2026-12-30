# Embedding workload generation (#1365)

This recipe produces real semantic embeddings for the opt-in
`tier5_embedding_workloads` benchmark. It runs on workstations and in the explicit
`vector-generated` mode of Bench Product. The committed
[`crates/cassie-e2e/tests/corpus/embeddings/manifest.json`](../../crates/cassie-e2e/tests/corpus/embeddings/manifest.json) holds
the recipe, pins, query splits and checksums. Each run regenerates the files
under the ignored `target/embeddings/` directory. Corpus text and generated
vectors stay in that run's storage.

## Sources

- Corpus: CQADupStack (StackExchange duplicate-question retrieval) in its BEIR packaging,
  Hugging Face dataset `BeIR/cqadupstack` at the revision pinned in the manifest (card
  license `cc-by-sa-4.0`; upstream repository <https://github.com/D1Doris/CQADupStack>,
  Apache-2.0 code, cite Hoogeveen et al., ADCS 2015). All 12 subforums are combined.
- Models: `BAAI/bge-small-en-v1.5` (384 dimensions) and `BAAI/bge-base-en-v1.5` (768
  dimensions), both MIT, at the commit revisions pinned in the manifest.

## Pipeline

1. Documents are every BEIR corpus document that is not a BEIR query document, ordered by
   `sha256("select:" + id)` (then id); a set is the first N, so 10k is a prefix of 100k.
2. Text is `title + "\n" + body`, whitespace-normalized, truncated by the model to 256
   tokens. Queries are the BEIR query documents embedded identically.
3. Vectors are L2-normalized and stored as little-endian float32 rows. Chunks of 1000
   documents are embedded independently so the 10k files are a bit-exact prefix of the 100k
   files on one machine and library set.
4. Queries are ordered by `sha256("split:" + id)`; the first 1000 are the tuning ids, the
   next 1000 are the held-out ids. They are frozen in the manifest.
5. Tenant columns `t1`, `t10`, `t50` (1%, 10%, 50% selectivity) come from
   `sha256("tenant:" + id) mod 100` and are computed by the Rust runner from the ids file.

## Commands

```sh
# once, from the repository root (Python 3.12)
python3.12 -m venv target/embeddings/venv
target/embeddings/venv/bin/pip install -r tools/embeddings/requirements.txt

# 10k set for both models (fills file checksums and query splits into the manifest)
target/embeddings/venv/bin/python tools/embeddings/generate.py \
  --models bge-small,bge-base --sets 10k --update-manifest

# 10k and 100k sets for both models (100k contains the 10k prefix)
target/embeddings/venv/bin/python tools/embeddings/generate.py \
  --models bge-small,bge-base --sets 10k,100k --update-manifest
```

Pass `--threads N` (and `OMP_NUM_THREADS=N`) to cap the torch CPU threads on a shared
machine. `--device` accepts `cpu` (the default) or an available accelerator such as `cuda`.
Thread count, device, and library versions can change the last bits of the vectors, so a regenerated
set records its own checksums. When regenerating only one model on a different device, pass
`--models <model>` and `--update-manifest` so the other model's recorded files remain intact.

Expected cost on a 10-core Apple-silicon laptop CPU (device `cpu`): about 3.5 minutes for
`bge-small` and 5 to 6 minutes for `bge-base` per 10k documents, so roughly 35 and 60
minutes for the 100k set. Downloads are about 1 GB of parquet plus two model checkpoints
(under `target/embeddings/cache/`). Output: 15 MB (10k, 384d), 31 MB (10k, 768d), 154 MB
(100k, 384d), 307 MB (100k, 768d), plus small id files.

Generation prints the SHA-256 of every output. `--update-manifest` writes the
checksums to the manifest. A different CPU or library version can change the
last bits, so the checksums identify the exact input bytes for that run.

For hosted generation, choose `vector-generated` in **Bench Product** on
`main`. The standard Linux x86-64 runner uses Python 3.12 and the pinned CPU
requirements. It generates one selected model and set once, then verifies the
recipe and query splits with `.files` excluded from the comparison. It also
matches the document and query ID file checksums to the committed pins. The
checkout's temporary manifest supplies the generated vector checksums to the
benchmark loader. Each algorithm and tuning point uses those same bytes.
The artifact retains checksums, run metadata and raw measurement JSON with
committed query IDs. Downloaded files, generated vectors, ID lists, caches
and command logs stay in the disposable runner. See [Bench Product](../../docs/benchmarks.md#running-registered-benchmarks)
for the dispatch inputs and scope of each profile.

## Running the benchmark

```sh
CASSIE_BENCH_EMBEDDING_WORKLOADS=1 CASSIE_BENCH_EMBEDDING_SETS=10k \
  cargo bench --locked --bench tier5_embedding_workloads
```

Optional: `CASSIE_BENCH_EMBEDDING_MODELS` (default `bge-small,bge-base`),
`CASSIE_BENCH_EMBEDDING_TUNING_POINTS` (default 2 per index, maximum 2),
`CASSIE_BENCH_EMBEDDING_QUERY_LIMIT` (caps queries per split, smoke runs only).

The runner verifies the SHA-256 of every file against the manifest and stops with a pointer
here when a file is missing or changed. It computes exact top-20 ground truth by brute force
(ordering and tie policy in the manifest), caches it next to the vectors with a checksum
sidecar, loads the rows into a local-disk Cassie, and measures per metric (cosine, L2) x
algorithm (exact, HNSW, IVFFlat) x filter (unfiltered, 1%, 10%, 50%) x tuning point. Raw
results, including per-query recall and latency, are written to
`target/embeddings/results/*.json`. ANN rows and exact or exact-fallback rows are reported
separately and exact fallbacks never count as ANN evidence. Peak query memory is the
process peak of one configuration (index plus metric), shared by its filter rows.

The JSON and console `fallback_rate` is zero for a requested `exact` search. For an
indexed configuration it is the fraction of queries in the filter and split that used
exact search. Both `ann` and `exact_fallback` rows report that same fraction. A plan that
uses exact search for every query reports one, even when no ANN execution was attempted.

### Post-index maintenance

Each configuration starts from a fresh copy of the same local-disk base. After index
creation (or immediately for exact search), before warmup, the runner negates an evenly
spaced 1% of document vectors. It rounds the count up and includes both endpoints when
selecting more than one row. The runner commits sequential SQL `UPDATE` batches over the
original ordinal-string `_id` keys. The default cap is 25 rows. Set
`CASSIE_BENCH_EMBEDDING_UPDATE_BATCH_ROWS` to an integer from 1 through 500 to select a
different fixed cap. Keep the cap and memory budgets identical across algorithms in a
comparison. At 100k, 25 means 40 statements and 500 means two. Bulk HNSW maintenance can
rebuild the graph, while IVFFlat can refresh every membership even for a small change.
Changing the cap changes the work. There is no adaptive retry or index removal.
A failed index build stops the run with its SQLSTATE and original error. The runner
never substitutes another metric. A query against a successfully built index can still
take the planner's labelled exact fallback.

Each row's `post_index_update` object records the selection, document count, target and
actual fractions, verified `row_count`, `batch_row_cap`, `batch_count`, and `elapsed_ms`.
This time sums execution of the committed statements including `RETURNING _id, embedding`.
SQL construction and verification are outside the timer. Every batch must return each
requested ID exactly once with its exact replacement components, in any order. A failure
identifies the configuration, phase and affected batch and stops the run. Build, warmup
and measured queries remain separate. The exact top-20 oracle uses the same updated
in-memory corpus. Retain `vector_sha256` and `updated_documents_sha256` alongside the
original model revision, document and query hashes. Keep CPU regenerations with different
hashes separate from the pinned results.

The runner records the requested native storage budget (null for automatic sizing),
Midge's actual local configuration including its transaction pool, and effective query
limits under `post_index_update.memory`. The query budget and the native storage budget
are independent. Midge can spill local transaction operations when its resident pool
fills. A small batch alone does not guarantee admission. These are **trial settings** for
a single model, metric and tuning point, with one query per split. They do not establish
successful spill, recall or latency qualification. Repeat with all three algorithms
using the same settings and separate output directories.

```sh
# Use the manifest-verified files under target/embeddings.
CASSIE_BENCH_EMBEDDING_WORKLOADS=1 CASSIE_BENCH_EMBEDDING_SETS=10k \
  CASSIE_BENCH_EMBEDDING_MODELS=bge-base CASSIE_BENCH_EMBEDDING_METRICS=cosine \
  CASSIE_BENCH_EMBEDDING_ALGORITHMS=ivfflat CASSIE_BENCH_EMBEDDING_TUNING_POINTS=1 \
  CASSIE_BENCH_EMBEDDING_QUERY_LIMIT=1 CASSIE_STORAGE_MEMORY_BUDGET_BYTES=67108864 \
  CASSIE_BENCH_EMBEDDING_QUERY_MEMORY_BUDGET_BYTES=34359738368 \
  cargo bench --locked -p cassie-e2e --bench tier5_embedding_workloads
# For 100k use CASSIE_BENCH_EMBEDDING_SETS=100k and CASSIE_STORAGE_MEMORY_BUDGET_BYTES=536870912.
# To test two bulk commits at 100k also set CASSIE_BENCH_EMBEDDING_UPDATE_BATCH_ROWS=500.
```

For an exact-versus-ANN p95 comparison, use an otherwise idle machine and run at least five
independent exact/ANN pairs for the same corpus, model, metric, filter, tuning point, and held-out
query IDs. Start a fresh runner process for each side of a pair, keep each process's work/results
directory separate, and alternate which side runs first between pairs. Retain every raw JSON file.
Report each pair's p95 and the paired ANN-minus-exact p95 difference. Estimate a 95% interval with
10,000 paired bootstrap resamples: resample run pairs and held-out query IDs, using the same
resampled IDs for exact and ANN within each pair. Claim an ANN p95 improvement only when the
interval's upper bound is below zero; retain noisy or mixed outcomes as inconclusive.

## Synthetic control and tuning points

- `synthetic` is the deterministic control profile: 64 unit cluster centers plus per-component
  Gaussian noise, 384 dimensions, L2-normalized, generated in memory from the manifest
  `synthetic_control` section (SplitMix64 streams, `f32` arithmetic only, bit-identical on every
  platform). It has no files; the manifest records the SHA-256 of each generated set and the
  runner stops if a regenerated set differs. It uses the same 10k and 100k set sizes, the same
  tenant columns and the same tuning and held-out query labels as the real corpus.
- `index_tuning` in the manifest declares the swept candidates and the two selected points per
  index (HNSW `ef_search`, IVFFlat `probes` as permille of `lists`). Selection rule: use only the
  tuning split of the 10k set. Run `CASSIE_BENCH_EMBEDDING_SWEEP=1` (tuning split, every
  candidate), then per index take the smallest candidate whose mean recall@20 is at least 0.90
  in every ANN-served metric x filter cell of both real-embedding models, plus the next larger
  candidate. The synthetic control is swept and recorded (`index_tuning.selection_record`) but does
  not gate; it is the hard-negative control (its HNSW recall stays below 0.90 at every swept
  `ef_search`). The committed sweep used the first 250 tuning queries
  (`CASSIE_BENCH_EMBEDDING_QUERY_LIMIT=250`) on a shared machine.
- For k = 20 HNSW searches `max(ef_search, 64 * k) = max(ef_search, 1280)` candidates, so an
  `ef_search` below 1280 is the same operating point as 1280 and the grid starts there. Held-out
  queries are reported at the chosen points and never used to choose them.
- `CASSIE_BENCH_EMBEDDING_RECALL_ONLY=1` skips the exact configuration and the warmup; use it
  for recall and candidate counts at 100k. Its wall times are not quiet-machine measurements.
- `CASSIE_BENCH_EMBEDDING_ALGORITHMS` (`exact,hnsw,ivfflat`) and `CASSIE_BENCH_EMBEDDING_METRICS`
  (`l2,cosine`) split a run across processes; give each process its own
  `CASSIE_BENCH_EMBEDDINGS_DIR` (symlinks to the generated files are enough) because the work
  directory is shared by name.
- `CASSIE_BENCH_EMBEDDINGS_DIR` points the runner at another directory of generated files.
