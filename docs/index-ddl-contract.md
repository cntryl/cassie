# Index DDL contract for row-authoritative tables

This note records the bounded SQL index contract owned by [issue #842](https://github.com/cntryl/cassie/issues/842) for the v0.2.0 Query and Retrieval milestone. It extends the current [SQL Compatibility Profile](sql-dialect-profile.md) and [Feature Support](feature-support.md); it does not establish PostgreSQL-wide index parity.

The original syntax and catalog comparisons used PostgreSQL 18.6.
See [CREATE INDEX](https://www.postgresql.org/docs/18/sql-createindex.html),
[index types](https://www.postgresql.org/docs/18/indexes-types.html),
[DROP INDEX](https://www.postgresql.org/docs/18/sql-dropindex.html), and
[REINDEX](https://www.postgresql.org/docs/18/sql-reindex.html). PostgreSQL's
documents describe the original reference behavior. Use the version in the
[SQL Compatibility Profile](sql-dialect-profile.md) for new comparisons.
Cassie's local tests provide executable evidence for the Cassie contract.

## Storage boundary and method names

Midge 0.5.2 publicly exposes an engine, key-value transactions, and ordered
key/value scans. It does not expose SQL index access methods or PostgreSQL
operator classes. Cassie owns its SQL index definitions and builds index state
inside the existing Midge database family. No second storage layer or Midge
engine change is part of this contract.

| SQL method | Cassie behavior | Boundary |
| --- | --- | --- |
| Omitted or `USING btree` | Row-authoritative scalar index. This is the selected method for primary, secondary, composite, unique, expression, partial, and covering indexes. | The scalar entries use Cassie key encoding in Midge. PostgreSQL key modifiers and selected operator-class names are catalog metadata; they do not change Midge key encoding, comparison, or acceleration. |
| `USING fulltext` | Cassie full-text posting index for one `TEXT` field, used by Cassie's `search`, `search_score`, and `snippet` behavior. | This is a Cassie method. The virtual PostgreSQL catalog maps the full-text index to GIN's access-method OID/name for its selected descriptor shape; that mapping does not provide SQL GIN operator classes or GIN maintenance semantics. |
| `USING vector` | Cassie vector retrieval index over one `VECTOR(n)` field, with a required text/JSON `source_field`. | This is a Cassie method, not PostgreSQL's hash/GIN/GiST family or an extension ABI. Its metric and retrieval index type are Cassie options. |

`USING hash` is parsed so Cassie can return a deterministic unsupported-feature
error, then rejected by binding before catalog publication. Midge's ordered
key/value API does not establish PostgreSQL Hash semantics: PostgreSQL Hash
indexes store hash codes and support equality-only search. Cassie does not
claim that behavior. SQL `USING gin`, GiST, SP-GiST, and BRIN methods are
unsupported. Use `USING fulltext` for Cassie's full-text search. Other method
names are unsupported. The rejection regression for scalar Hash is
[`should_reject_hash_indexes_until_storage_supports_the_method`](../tests/compatibility/lifecycle/indexes/index.rs);
the selected-method rejection cases are in
[`selected_access_methods.rs`](../tests/compatibility/lifecycle/indexes/selected_access_methods.rs).

## Selected scalar btree syntax and options

The default method is btree. The selected row-authoritative scalar forms are:

- Primary and secondary indexes, multiple keys, unique keys, `NULLS
  [NOT] DISTINCT` on unique indexes, expressions, partial predicates, and
  `INCLUDE` fields.
- `CREATE INDEX IF NOT EXISTS` for a named index and generated names for
  unnamed `CREATE INDEX ON table (...)` forms.
- Per-key `ASC`/`DESC` and `NULLS FIRST`/`LAST`. Defaults are omitted from the
  rendered definition. The metadata does not change the Midge key comparator.
- The `text_pattern_ops`, `varchar_pattern_ops` and `bpchar_pattern_ops` operator
  classes on `TEXT`, `CHAR`, or `VARCHAR` field keys. An optional `pg_catalog.`
  qualifier is normalized. The class is recorded in the catalog but does not provide PostgreSQL pattern-operator acceleration.
- `WITH (fillfactor = n, deduplicate_items = bool)`, where `n` is 10 through
  100 and `bool` accepts `on`/`true`/`yes`/`1` or `off`/`false`/`no`/`0`.
  `ALTER INDEX ... SET/RESET` supports these same two parameters. Cassie stores
  and reports these options as metadata; they do not tune Midge index layout.

Other scalar operator classes and storage parameters are rejected. Scalar
`USING hash` is rejected. `INCLUDE`, ordered key modifiers, and operator
classes are selected only for scalar btree indexes; they are rejected for
FullText and Vector indexes. Unique and partial definitions are selected only
for scalar btree indexes. Cassie rejects `UNIQUE` and `WHERE` on FullText or
Vector indexes before publishing catalog or vector metadata; those index
builders do not implement uniqueness or predicate filtering.

Focused evidence already present in the repository includes:

- [`should_preserve_operator_class_with_mixed_btree_key_modifiers`](../tests/compatibility/lifecycle/indexes/operator_class_key_modifiers.rs)
  and [`should_reject_unselected_btree_operator_classes`](../tests/compatibility/lifecycle/indexes/operator_class_key_modifiers.rs).
- [`should_publish_partial_btree_index_clause_metadata`](../tests/compatibility/lifecycle/indexes/included_partial_indexes.rs)
  and [`should_publish_unique_index_nulls_not_distinct_metadata`](../tests/compatibility/lifecycle/indexes/nulls_not_distinct.rs).
- [`should_update_index_storage_parameter_catalog_state`](../tests/compatibility/lifecycle/indexes/storage_parameter_options.rs)
  and [`should_store_btree_deduplicate_items_option`](../tests/compatibility/lifecycle/indexes/storage_maintenance/semantics.rs).
- [`should_preserve_partial_index_results_after_reindex_with_null_keys`](../tests/compatibility/lifecycle/indexes/reindex_options.rs)
  and [`should_maintain_partial_index_entries_through_predicate_changing_writes`](../tests/compatibility/lifecycle/indexes/partial_index_query_equivalence.rs).

## Full-text and vector options

`USING fulltext (field)` accepts exactly one `TEXT` field and no expression or
`INCLUDE` key. Supported `WITH` keys are:

- `boost` (default `1`) and `k1` (default `1.2`): finite numbers greater than
  or equal to zero. `boost` scales a score and never decides a match: a row
  containing a query term matches with `boost = 0` and scores `0`. Scores are
  always finite: BM25 is evaluated in an overflow-safe form for any finite `k1`,
  and a product that would exceed the largest finite `f64` saturates there.
- `b`: finite number in `[0, 1]`; default `0.75`.
- `analyzer`: `standard` (default) or `simple`. `simple` defaults stop words to
  `none`; `standard` defaults them to `english`.
- `tokenizer`: `standard` (default) or `whitespace`.
- `case_folding`: Boolean, default `true`; `accent_folding`: Boolean, default
  `false`. Both accept `true`/`false`, `on`/`off`, or `1`/`0`.
- `stop_words`: `english` or `none`. Only an explicitly given value is
  persisted; otherwise the analyzer decides (see above), so
  `ALTER INDEX ... SET (analyzer = ...)` changes the default in both directions
  while an explicit `stop_words` (at `CREATE` or `ALTER`) keeps winning.
  `RESET (stop_words)` returns to the analyzer default.
- `stemming`: `none` (default) or `english`.
- `synonyms`: absent (default) or a quoted string of symmetric equivalence
  groups (see below).

### Analysis and language normalization contract (#1366)

- **Language scope.** `stemming = english` applies the Snowball English
  (Porter2) stemmer. No other language is supported; other values are rejected.
- **Default preservation.** An index without `stemming`/`synonyms` (or with
  `stemming = none` and no synonyms) keeps its exact current token stream and
  rankings.
- **Normalization order.** case fold, accent fold, tokenize, stop words, stem,
  then synonym expansion matched on stemmed forms. Indexing, `search()`,
  `search_score()`, snippets and highlighting all use this one pipeline.
- **Dotted I.** with `case_folding = true`, uppercase dotted `İ` folds to `i`
  as in the PostgreSQL 18.6 `en_US.UTF-8` simple-analyzer case. This does not
  make precomposed and decomposed accents equivalent while `accent_folding` is
  off, and indexing and queries use the same mapping.
- **Highlighting.** Spans are the source byte ranges of the original tokens
  whose analyzed (stemmed/synonym-expanded) form equals a query term.
- **Synonym format.** `synonyms = 'car,auto;tv,television'`: groups separated by
  `;`, members separated by `,`. Each group is a symmetric equivalence set: a
  member matches every other member. Groups are not directional and members are
  analyzed through the pipeline up to stemming before comparison. Any other
  syntax (for example `=>`) is rejected with an error. A term in two groups,
  an empty group or a group with fewer than two members is rejected, so
  expansion cannot cycle or chain.
- **Limits.** At most 256 groups, 16 members per group, 64 bytes per member, and
  16 KiB for the whole option string. Violations are rejected before publication.
- **Expansion.** Synonyms expand at index time: a document token that belongs to
  a group is indexed under the group's canonical (lexicographically smallest
  stemmed) member. Query terms are mapped to the same canonical member.
- **Change surface.** `synonyms` is accepted on `CREATE INDEX ... WITH (...)`.
  `ALTER INDEX name SET (...)` / `RESET (...)` on a full-text index accepts only
  the analyzer and scoring option keys above and rebuilds the index. The ALTER
  handler is thin; the rebuild and publication live in
  `Midge::alter_fulltext_index_analyzer`.
- **Versioning and rebuild.** Persisted metadata records the analyzer
  configuration, including `stemming` and the synonym map. English stemming uses
  state version 6 for Snowball 3.2.1, and other analyzers use version 5. Startup
  rebuilds postings from source when their version differs from the active
  analyzer's version. For an existing English-stemmed index, groups whose members
  acquire the same stem use that stem, and groups that now share a stem are
  combined. Their original option text is preserved. New or changed analyzer
  definitions continue to use the validation above.
  The active analyzer generation is the `analyzer_version` index option (absent
  means 1, incremented by every ALTER), visible in `pg_class.reloptions`
  together with non-default `stemming` and `synonyms`.
- **Publication and writers.** The new postings, manifest and index options
  commit in one transaction while the collection write gate is held for the whole
  rebuild. Readers keep the previous generation and analyzer until it commits.
  Document writers take the same gate and read index metadata after acquiring
  it, so a writer either commits before the rebuild (and is re-analyzed by it) or
  waits and maintains the index with the new analyzer; it never waits on the
  publisher while holding another lock. BM25 statistics are recomputed over the
  new generation. A rejected change publishes nothing. Different indexes and
  databases keep independent configurations.

Unknown keys, unsupported values, `UNIQUE`, partial predicates, multiple
fields, expressions, ordered modifiers, operator classes, and `INCLUDE` are
rejected. Unsupported clauses are tested by
[`should_reject_unique_fulltext_index_before_publication`](../tests/compatibility/lifecycle/indexes/selected_access_methods.rs)
and
[`should_reject_partial_fulltext_index_before_publication`](../tests/compatibility/lifecycle/indexes/selected_access_methods.rs);
full-text option parsing and validation cases are in
[`tests/parser_types/grammar/indexes/semantics.rs`](../tests/parser_types/grammar/indexes/semantics.rs).

`USING vector (vector_field)` accepts exactly one declared `VECTOR(n)` field
and requires `source_field` to name a `TEXT` or `JSON` field. `metric` defaults
to `cosine` and accepts `cosine`, `l2` (also `euclidean` and
`euclidean_distance`), or `dot` (also `dot_product`). `index_type` is
`bruteforce` (default), `hnsw`, or `ivfflat`.
The accepted type-specific options are:

| Index type | Options and defaults | Bounds |
| --- | --- | --- |
| `hnsw` | `m=16`, `ef_construction=64`, `ef_search=40` | `m` 2–128; `ef_construction` from `m` through 4096; `ef_search` 1–4096 |
| `ivfflat` | `lists=64`, `probes=1`, `training_sample_size=max(lists * 40, 1)`, `training_seed=1` | `lists` 1–65,536; `probes` 1–`lists`; `training_sample_size` from `lists` through 10,000,000; `training_seed` from 0 through the platform `usize` maximum |
| `bruteforce` | No type-specific options | HNSW and IVFFlat options are rejected |

Unknown options and options belonging to another index type are rejected.
`UNIQUE`, partial predicates, multiple fields, expressions, ordered modifiers,
operator classes, and `INCLUDE` are rejected. Unsupported clauses are tested by
[`should_reject_unique_vector_index_before_publication`](../tests/vector_embeddings/vectors/vector_index_drop.rs)
and
[`should_reject_partial_vector_index_before_publication`](../tests/vector_embeddings/vectors/vector_index_drop.rs);
the vector method and option cases are in
[`vector_indexes.rs`](../tests/vector_embeddings/vectors/vector_indexes.rs) and
[`ivfflat_indexes.rs`](../tests/vector_embeddings/indexes/ivfflat/ivfflat_indexes.rs).

### Accepted dotted I case folding (#1454)

This correction is accepted for implementation in
[#1454](https://github.com/cntryl/cassie/issues/1454). With the `simple`
analyzer and case folding enabled, uppercase dotted `İ` in `İstanbul`
must match `istanbul` as observed on PostgreSQL 18.6 with `en_US.UTF-8`.
Apply the same mapping when indexing and searching. Preserve behavior with
case folding disabled and the existing `accent_folding` behavior. This
correction leaves composed and decomposed accents distinct when accent folding
is off. Before publishing the change, establish how existing `simple` indexes
are rebuilt or versioned so queries never mix analyzer rules across generations.

## Drop and rebuild

`DROP INDEX [IF EXISTS] [schema.]name` drops an index without an `ON table`
clause. An explicit schema is exact; an unqualified name resolves the first
matching index in the session search path in the current database. This
resolution applies to all registered index kinds, including Cassie FullText
and Vector indexes. The legacy `DROP INDEX name ON table` form remains an
accepted extension. `DROP INDEX CONCURRENTLY` is unsupported.

A transaction that drops a scalar index may give its name to another index at
once, with `CREATE INDEX` or `ALTER INDEX ... RENAME TO`. Rolling back, also to
a savepoint, restores the dropped index. After a committed drop the name stays
reserved until the queries that still read the old index have ended.

`REINDEX INDEX name` and `REINDEX TABLE name` rebuild selected scalar btree
indexes from stored rows outside active transactions. Table rebuild is
rejected if the table contains a non-scalar index. The only accepted explicit
option set is `(VERBOSE FALSE, CONCURRENTLY FALSE)`. Schema, database, system,
concurrent, and verbose rebuilds are unsupported. REINDEX does not refresh
materialized rows. FullText and Vector indexes do not have a selected SQL
REINDEX path. REINDEX also rebuilds an index of an earlier version that startup
could not rebuild; see "Indexes of earlier versions" in
`indexes-and-constraints.md`.

The scalar behavior is covered by
[`should_drop_only_the_schema_qualified_index_without_an_on_clause`](../tests/compatibility/lifecycle/indexes/index.rs),
[`should_drop_the_first_unqualified_index_in_search_path_order`](../tests/compatibility/lifecycle/indexes/drop_index_if_exists_scope.rs),
[`should_reindex_with_explicit_nonconcurrent_options_while_preserving_rows`](../tests/compatibility/lifecycle/indexes/reindex_options.rs),
and [`should_preserve_partial_index_results_after_reindex_with_null_keys`](../tests/compatibility/lifecycle/indexes/reindex_options.rs).
The FullText and Vector drop equivalence regressions added with this note are
[`should_preserve_fulltext_search_results_after_schema_qualified_drop`](../tests/search/index_lifecycle/fulltext_drop.rs)
and [`should_preserve_vector_top_k_results_after_schema_qualified_drop`](../tests/vector_embeddings/vectors/vector_index_drop.rs).

## Acceptance boundary

The v0.3 scalar-index lifecycle evidence in PR #1140 remains complete and is not
repeated here. This note records the v0.2 method and SQL DDL boundary plus the
remaining cross-kind drop and unsupported-clause evidence. No persistent
format, pre-release compatibility, or migration between development builds is
introduced by this contract.

This issue note does not qualify transactional publication or rollback of
index DDL; that evidence is owned by #833. `COMMENT ON INDEX` remains with
[#845](https://github.com/cntryl/cassie/issues/845), and column-authoritative
index lifecycle remains with [#1111](https://github.com/cntryl/cassie/issues/1111).
