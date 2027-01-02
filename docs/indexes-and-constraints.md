# Indexes and Constraints

Cassie keeps stored row and field values as the source of truth and uses indexes, constraints, and analytical overlays to preserve correctness and accelerate reads. Midge remains the direct storage layer for all persisted index and constraint metadata.

## Support Summary

Implemented behavior and limits are documented in [Feature Support](feature-support.md).

| Area | Guarantee |
| --- | --- |
| Primary key indexes | Identity, point lookup, duplicate rejection, catalog metadata |
| Unique constraints | Duplicate rejection over supported keys |
| NOT NULL | Write-time validation |
| CHECK | Deterministic scalar validation |
| DEFAULT | Default value application on supported write paths |
| Foreign keys | Projection validation with documented limits |
| Generated columns | `GENERATED ALWAYS AS (...) STORED`, computed on every write; see [generated columns](#generated-columns) |
| Secondary scalar indexes | Equality and range acceleration |
| Composite indexes | Left-prefix planning for supported predicates |
| Covering indexes | INCLUDE metadata and covered-read planning |
| Partial indexes | Exact normalized predicate matching |
| Expression indexes | Deterministic expression matching |
| Full-text indexes | Cassie inverted index and BM25 support |
| Vector indexes | Declared exact, HNSW and IVFFlat candidate/reranking contracts; no pgvector extension ABI promise |
| Time-series indexes | Fixed positive minute/hour/day UTC widths, bucket-native membership, authoritative fallback, diagnostics and restart-safe metadata |
| Column-batch indexes | Covered scans, segment pruning, aggregate acceleration |
| Retention policies | Explicit timestamp-based cleanup with catalog and metrics diagnostics |

## Support by storage mode

Every table is either row-authoritative or column-authoritative (see the
[columnar table contract](columnar-table-contract.md)). Constraints and derived
indexes are built and maintained from authoritative field values in both modes;
behavior in the table above applies to both.

| Feature | Row table | Column table |
| --- | --- | --- |
| NOT NULL, CHECK, DEFAULT, identity, generated columns, domains | Supported | Supported, same SQLSTATEs |
| PRIMARY KEY, UNIQUE, `ON CONFLICT` | Supported | Supported, same SQLSTATEs |
| FOREIGN KEY (referencing or referenced side, either mode) | Supported | Supported, including referential actions |
| Scalar btree, unique, partial, expression indexes | Supported | Supported |
| Full-text BM25, vector HNSW/IVFFlat, hybrid retrieval | Supported | Supported |
| Time-series indexes | Supported | Supported |
| `CREATE INDEX ... USING column` (column-batch accelerator) | Supported | `0A000`, nothing published: the table is already column-authoritative |

Equivalence evidence: [constraints](../tests/columnar_surface/constraint_equivalence.rs)
and [indexes](../tests/columnar_surface/index_equivalence.rs).

## Design Rules

- Row blobs remain the correctness fallback.
- Indexes accelerate reads; they do not become a second storage abstraction.
- Metadata must persist, hydrate after restart, and clean up on drop/rename/rebuild paths.
- Planner-selected indexes must preserve query semantics.
- Unsupported or unsafe acceleration paths must fall back deterministically.
- User-visible planner choices should appear in EXPLAIN or metrics when they affect performance.

## Constraint metadata and reservation identity

Constraint metadata, unique-owner publication and cleanup use the canonical
relation identity: unqualified names resolve in the configured default database's
`public` schema; schema-qualified names use that database; database-qualified
names retain their explicit database and schema. Equivalent spellings address
one constraint set and one reservation owner namespace.

Both `Midge::save_constraints` and
`Midge::save_constraints_with_unique_reservations` validate existing rows and
backfill newly single-column UNIQUE/PRIMARY KEY owners before publishing the
constraint metadata. Invalid existing duplicates reject publication with the
declared constraint identity. Constraint removal uses
`save_constraints_and_release_unique_reservations`; its durable cleanup is
replayed on restart. Publication’s metadata-only branch uses a private writer to terminate public-save
delegation. Empty cleanup uses the public validation/backfill path; removal
metadata and cleanup intent are written atomically. The existing gate order and
recovery machinery remain in use.

Cassie is predeployment. This repair selects canonical keys directly; no legacy
record migration or compatibility reader is required. SQL writes check a unique
value against its reservation instead of reading the table
([performance contract](performance-contracts.md#unique-checks-and-staged-rows)).
Broader constraint ingress/integration acceptance remains tracked by #769. The namespace/backing repair is tracked by #953;
executed results are recorded in [Validation](testing/validation.md). The repair does not establish the broader constraint acceptance criteria.

## Scalar and Composite Indexes

Scalar and composite indexes support common equality and range filters.

```sql
CREATE INDEX ON applications (tenant_id, status);
CREATE INDEX ON applications (tenant_id, status, created_at);
```

Supported predicate shapes include:

- Equality on indexed fields.
- Range predicates on supported scalar fields.
- Left-prefix composite lookup.
- Combined predicates extracted from simple conjunctions.
- JSON scalar indexes and `UNIQUE` reservations support objects and arrays using deterministic JSON serialization with recursively sorted object keys. Native SQL `ARRAY` values also work in primary, unique, and secondary scalar indexes. Range predicates and index-ordered reads on JSON fields fall back to row scans because integer and float key tags are separate even when the executor compares those values numerically.
- Scalar btree definitions accept `ASC`/`DESC`, `NULLS FIRST`/`LAST`, `NULLS [NOT] DISTINCT` for unique indexes, and the selected `text_pattern_ops` class for text-like fields. The default unique-index policy treats NULL keys as distinct; `NULLS NOT DISTINCT` persists that policy, rejects duplicate NULL keys, and is reported by `pg_index.indnullsnotdistinct` and `pg_get_indexdef`.
- Column- and table-level `UNIQUE NULLS [NOT] DISTINCT` constraints use the same NULL policy and create a scalar backing index, including for composite keys. `ALTER TABLE ... ADD CONSTRAINT name UNIQUE ... NOT DEFERRABLE [INITIALLY IMMEDIATE]` and its `UNIQUE NULLS NOT DISTINCT` form accept explicit immediate timing and report `condeferrable = false` and `condeferred = false`. Deferred timing requests remain unsupported. `pg_constraint.conindid` reports the backing index using Cassie's text display-label catalog representation. A constraint-owned index cannot be dropped directly (`2BP01`); dropping the constraint removes its index. Evidence includes [`should_enforce_composite_unique_nulls_not_distinct_constraint`](../crates/cassie-e2e/tests/compatibility/lifecycle/constraints/constraint_control.rs), [`should_accept_explicit_not_deferrable_on_added_named_unique_constraints`](../crates/cassie-e2e/tests/compatibility/lifecycle/constraints/constraint_control.rs), [`should_accept_initially_immediate_on_added_named_unique_constraints`](../crates/cassie-e2e/tests/compatibility/lifecycle/constraints/constraint_control.rs) and [`should_preserve_unique_null_policy_after_restart`](../crates/cassie-e2e/tests/storage_indexes/indexes/scalar_indexes/restart.rs).
- Table-level UNIQUE constraints in `CREATE TABLE` and `ALTER TABLE` accept `INCLUDE` payload columns and the selected btree storage parameters `fillfactor` and `deduplicate_items`; INCLUDE fields do not participate in uniqueness, and duplicate, key-overlapping, or unknown INCLUDE fields are rejected. `ALTER TABLE ... ADD [CONSTRAINT name] UNIQUE USING INDEX name` adopts an eligible unique btree index with default key ordering and no expression keys or partial predicate. A named constraint renames the adopted index while preserving its catalog identity, NULL policy, and unique reservation namespace; dropping the constraint removes it and its reservations. Evidence: [`should_preserve_include_columns_on_a_unique_constraint_index`](../tests/compatibility/lifecycle/constraints/extended_constraint_forms.rs), [`should_normalize_include_field_spelling_for_altered_unique_constraints`](../tests/compatibility/lifecycle/constraints/extended_constraint_forms.rs), [`should_attach_an_existing_unique_index_as_a_table_constraint`](../tests/compatibility/lifecycle/constraints/extended_constraint_forms.rs), [`should_keep_composite_unique_enforcement_after_constraint_adoption`](../tests/compatibility/lifecycle/constraints/extended_constraint_forms.rs), [`should_preserve_nulls_not_distinct_when_adopting_unique_index`](../tests/compatibility/lifecycle/constraints/extended_constraint_forms.rs), and [`should_protect_constraint_owned_index_until_constraint_drop`](../tests/compatibility/lifecycle/constraints/constraint/semantics.rs).
- Index and uniqueness keys of a column whose domain is over `NUMERIC`, `REAL` or `DOUBLE PRECISION` compare by value, so `1` and `1.0` are the same key. Creating such a domain, or first opening a database that has one, raises the storage layout to `cassie-midge-layout-v6-domain-index-keys`, which older versions refuse to open. That first open also rebuilds the keys of the affected tables. If a unique column already holds equal numbers written differently, startup fails, names the table and constraint, and changes nothing: remove the duplicate rows with the previous version, then upgrade.
- Index and uniqueness keys of `DATE`, `TIMESTAMP` and `TIMESTAMPTZ` columns, and of domains over them, sort by time, also for years before 1 and after 9999, so ranges and `ORDER BY` can read them from an index. Creating an index or a unique constraint on such a column, or first opening a database that has one, raises the storage layout to `cassie-midge-layout-v7-date-index-keys`, which older versions refuse to open. That first open also rebuilds the keys of the rows with such years. Restoring an older image does the same for the restored database.
- Index and uniqueness keys of `TIMESTAMPTZ`, `TIMETZ`, `INTERVAL`, `INET`, `CIDR`, `MACADDR`, `MACADDR8`, bit-string and `PG_LSN` columns, and of domains over them, are made from the value and not from its spelling, so `2026-01-05Z` and `2026-01-05 00:00:00+00` are the same key, and so are `24 hours` and `1 day`. Creating an index or a unique constraint on such a column, or first opening a database that has one, raises the storage layout to `cassie-midge-layout-v8-typed-index-keys`, which older versions refuse to open. That first open rebuilds the affected indexes. While it does, the layout is `cassie-midge-layout-v8-typed-index-keys-rebuilding`; if it is interrupted, the next start repeats it. If a unique column already holds equal values written differently, startup fails, names the table and constraint, and changes nothing: remove the duplicate rows with the previous version, then upgrade. Restoring an older image rebuilds the keys of the restored database before it becomes visible; if it holds such values, the restore fails and leaves no database. Foreign keys match by the same keys, so a child that says `24 hours` refers to a parent that says `1 day`.
- Scalar btree indexes accept `fillfactor` values from 10 through 100 and `deduplicate_items` values `on` or `off` in `CREATE INDEX ... WITH (...)` and `ALTER INDEX ... SET/RESET (...)`. These values are durable index metadata reported by `pg_class.reloptions` and `pg_get_indexdef`; they do not change Midge index layout or query behavior. Other btree parameters and SQL GIN, GiST, BRIN, and SP-GiST methods or options are unsupported; attempted CREATE statements reject without publishing an index. GIN pending-list cleanup, BRIN range maintenance, PostgreSQL `VACUUM`, and `ANALYZE` are unsupported. `ALTER INDEX ... ALTER COLUMN ... SET STATISTICS` is unsupported while truthful index-attribute rows and statistics targets remain pending under [#817](https://github.com/cntryl/cassie/issues/817), after its [#777](https://github.com/cntryl/cassie/issues/777) prerequisite.
- A modifier-bearing key list that mixes field and expression keys is rejected with SQLSTATE `0A000`; the current scalar index metadata does not preserve that mixed key order.
- For compatibility with the existing Cassie catalog surface, `pg_index.indexrelid` and `indrelid` are text display labels; `indexrelid_oid` and `indrelid_oid` provide their numeric OIDs. This does not claim PostgreSQL's native `pg_index` column types.

### Filters that an index covers in part

A `SELECT` on one row-store table can use an index that covers only some of its
conditions. The index names the rows that can match, the reader fetches just
those, and the whole filter is applied to each of them. This also works for
aggregates, `GROUP BY`, `DISTINCT`, window functions and any projection, and
includes rows that the transaction has changed. `UPDATE` and `DELETE` find their
rows in the same way.

- `WHERE owner = 5 AND note <> 'x'` reads the rows that an index on `owner` names.
- The constant can be an expression that has one value for the statement, such as
  `now() - INTERVAL '7 days'`, `70 + 7`, `'...'::uuid` or a parameter of another
  type. Volatile functions such as `clock_timestamp()` do not qualify.
- `IN` lists, `= ANY(array)`, `BETWEEN`, `OR` of indexed conditions, `LIKE 'abc%'`
  and tests of a boolean column use the index as well. Two indexes are combined
  when that leaves fewer rows to fetch.
- `ORDER BY key LIMIT n` follows an index on the key and applies the other
  conditions to each row it meets, until it has enough of them. The key can be
  text, which sorts by its bytes. This includes
  pages that start with a row comparison, such as
  `WHERE (score, id) > ($1, $2) AND status = 'paid' ORDER BY score, id LIMIT 20`.
  When hardly any row passes, it stops looking and sorts the table instead.
- A join reads the rows of each table that the conditions on that table allow.
  It starts with the side that has fewer of them, and looks up their keys in an
  index of the other side when that has at least four times as many rows as
  there are keys. This holds for inner and outer joins, on one or several
  columns, for integer and text keys and for columns of the same type.
- A subquery that mentions the row around it (`EXISTS`, `IN`, or a value such as
  `(SELECT count(*) FROM orders o WHERE o.customer_id = c.id)`) is planned once.
  For a few outer rows it looks up their keys in an index. For more of them, or
  without an index, it reads its tables once and keeps the rows by key. This
  needs an equality between a column of the subquery and the outer row, and also
  holds for `UPDATE`, `DELETE` and `MERGE`. A subquery with a volatile function
  runs for every row.
- Conditions on several keys of an index that mixes columns and expressions do
  not use this path.

How many rows the index names is only known when the statement runs. When they
are too many for the size of the table, the table is scanned. `EXPLAIN` lists the
indexes as `index_candidates=`, and `EXPLAIN ANALYZE` adds how many rows they
named as `index_candidate_rows=`, counted for that statement alone. When the
statement read only the named rows of its table, `EXPLAIN ANALYZE` reports
`access_path=index_candidates access_path_reason=rows-named-by-index
fallback_reason=none` in place of the planned path. Plain `EXPLAIN` runs nothing
and keeps the planned path. The counters `read_paths.index_candidate_reads`
and `read_paths.index_candidate_rows` add these up. Such a read does not count as
a collection scan. Evidence:
[`indexed_row_reads.rs`](../crates/cassie-e2e/tests/sql_queries/predicates/indexed_row_reads.rs)
and
[`indexed_conditions.rs`](../crates/cassie-e2e/tests/sql_queries/predicates/indexed_conditions.rs).

For the bounded #1604 scalar-index page shape, an exact singleton `SELECT *`
may use an otherwise eligible scalar index, then fetch each matching full row
through the ordinary document decoder. This preserves stored field spelling,
wildcard descriptors and row identity on row- and column-authoritative tables;
it is not a covering-index path and does not avoid full-row materialization.
Mixed wildcard projections and unsupported index/filter/order shapes retain
their existing fallback. The focused equivalence witness is
[`should_use_ordered_scalar_index_for_quoted_wildcard_pages_in_both_storage_modes`](../crates/cassie-e2e/tests/storage_indexes/read_paths/scalar_read_equivalence.rs).

### Rebuilding scalar indexes

`REINDEX INDEX name` rebuilds one existing scalar index from stored rows.
`REINDEX TABLE name` rebuilds every scalar index on the table. These forms run
outside active transactions; REINDEX is not part of Cassie's selected transactional
DDL set. Both forms
accept an optional `(VERBOSE FALSE, CONCURRENTLY FALSE)` option list; concurrent
rebuilds and verbose output are unsupported. Schema, database, and system
targets are also outside the selected support surface. `REINDEX TABLE` is
rejected when the table has a non-scalar index, so it never silently skips an
index type. Rebuilds take the collection writer gate and replace each index's
stored key prefix in a Midge data transaction. Focused coverage is in
[`should_rebuild_an_existing_index_with_reindex`](../tests/compatibility/lifecycle/indexes/index.rs),
[`should_rebuild_all_indexes_for_a_table`](../tests/compatibility/lifecycle/indexes/index.rs),
[`should_preserve_partial_index_results_after_reindex_with_null_keys`](../tests/compatibility/lifecycle/indexes/reindex_options.rs),
[`should_reindex_with_explicit_nonconcurrent_options_while_preserving_rows`](../tests/compatibility/lifecycle/indexes/reindex_options.rs),
[`should_reject_reindex_inside_an_explicit_transaction`](../tests/compatibility/lifecycle/indexes/reindex_options.rs),
[`should_serialize_scalar_index_rebuild_with_collection_writes`](../src/midge/adapter/scalar_indexes.rs),
and [`should_not_rebuild_scalar_index_from_metadata_removed_before_gate_acquisition`](../src/midge/adapter/scalar_indexes.rs).

NULL and non-finite values:

- Rows whose index key contains NULL are omitted from ordinary scalar index entries. Unique indexes declared `NULLS NOT DISTINCT` encode NULL keys for uniqueness enforcement. The planner uses a scalar index when every key column is compared with a value in the filter or is declared `NOT NULL` (or is part of the primary key).
- One nullable, unconstrained key is allowed when it is the leading `ORDER BY` key, NULLs sort last (`ASC` by default), and the query has a `LIMIT`. For example, `ORDER BY score LIMIT 10` or `WHERE status = $1 ORDER BY score LIMIT 10` on `(status, score)`, including an expression key such as `ORDER BY lower(title) LIMIT 10`. If the index yields fewer than `LIMIT + OFFSET` rows, execution falls back to the scan plus top-k sort so NULL-keyed rows are still returned.
- Other shapes decline the index: NULLs sorting first (`DESC` by default), no `LIMIT`, or a nullable key that is not the leading order key (for example `WHERE x > 1` on `(x, y)`).
- The full-text scalar prefilter and indexed join probes use a composite index only when its trailing key columns are `NOT NULL`.
- Comparisons with a NULL bind parameter match no rows.
- NaN and infinite float parameters are not index-encodable; range predicates that bind them fall back to the row scan, which orders NaN and infinities above every finite value. Writes reject non-finite float values instead of storing NULL.

Whole-number `FLOAT` keys:

- Integer-shaped values written to a `FLOAT` column (for example `INSERT ... VALUES (5)` or an `INT8` bind parameter) are indexed as floats, matching index backfill and query bounds. Unique reservation keys for `FLOAT` `UNIQUE` and primary key columns, and for unique scalar indexes, use the same float encoding.
- Scalar indexes on `FLOAT` columns that received such writes after the index was created, on a build before this rule, can hold entries that range and equality lookups miss. Drop and recreate those indexes to rebuild them from row blobs. No automatic migration runs.
- Rows written that way on an earlier build also hold integer-encoded unique reservation keys. A new write of the same whole-number value uses the float encoding, so its uniqueness check does not find them. Rewrite affected rows (for example `UPDATE t SET price = price`) so they store float-encoded reservations before relying on uniqueness for those values.

Out of scope unless separately documented:

- Arbitrary skip-column lookup.
- Operator-class behavior beyond metadata-only `text_pattern_ops` reporting, and collation-specific index behavior.
- Planner hints.

## Covering Indexes

Covering indexes use INCLUDE metadata to avoid row fetches when a query is fully covered.
A query that reads a `JSON` or `JSONB` column, or an array or composite value that
holds one, still fetches the rows: an index entry does not keep every digit of a
JSON number.

```sql
CREATE INDEX ON applications (tenant_id, status)
INCLUDE (id, created_at, applicant_name);
```

Expected behavior:

- Planner detects when projected fields are fully covered.
- Executor can return covered values without fetching row blobs.
- Row fetch remains the fallback when any required field is not covered.
- EXPLAIN and metrics should make covered-read choices visible.

## Partial Indexes

Partial indexes reduce index size for filtered read-model views.

```sql
CREATE INDEX ON applications (tenant_id, created_at)
WHERE status = 'approved';
```

Current guarantee:

- Predicate metadata is persisted and hydrated.
- Writes add entries only when the predicate matches.
- Planner selects the index when the query predicate has the same normalized expression representation.
- The predicate is evaluated from the same typed values as a query. See [Index expressions and conditions](#index-expressions-and-conditions).

Current limitation:

- Broader PostgreSQL-style predicate implication is not guaranteed.

## Expression Indexes

Expression indexes support deterministic expression lookup.

```sql
CREATE INDEX ON users (lower(email));
```

Current guarantee:

- Supported expression metadata is persisted and hydrated.
- Planner matching uses Cassie expression normalization.
- `pg_get_indexdef` formats accepted stored expression nodes as SQL; the cast and conditional-expression forms are covered by [`should_render_supported_expression_index_definitions`](../tests/compatibility/lifecycle/indexes/expression_index_definition.rs).
- Exact equality predicates on deterministic expression keys are storage-backed scalar index seeks.
- `ON CONFLICT` resolves unique expression-index conflicts through committed reservation keys and the transaction's staged keys.
- Projection fields that are not stored in the index are fetched from row blobs.
- Non-equivalent or unsupported expressions fall back to non-expression paths.
- A key is computed from the same typed values as a query. See [Index expressions and conditions](#index-expressions-and-conditions).

Current limitation:

- Full PostgreSQL expression equivalence, collation, and operator-class behavior is not guaranteed.
- Expression range scans and expression ORDER BY proofs are not claimed.

## Index Expressions And Conditions

A key expression and an index condition have the value that a query computes for
the row, for every column type. `(tags[1])`, `(abs(price))` and
`WHERE paid < total` compare elements, numbers and dates, not their stored text.
A write whose key or condition cannot be computed fails with the error of the
expression, for example `22012` for `((1 / v))` with `v = 0`. An expression with
the floating-point value `NaN` or infinity has no key and fails with `0A000`.
`CREATE INDEX` fails in the same way when it meets such a row, and leaves nothing
behind.

An index belongs to every session, so neither may depend on `TimeZone`,
`DateStyle` or `IntervalStyle`:

- `CREATE INDEX` refuses a conversion that such a setting decides with `42P17`.
  Examples are `at::date` and `at::text` for a `TIMESTAMPTZ`, `day::text` for a
  `DATE`, `note::date` for a `TEXT`, and a comparison of a `TIMESTAMPTZ` with a
  `DATE`. Conversions between text and `regclass`, the other `reg` types, enums
  and composite types are refused too, because names, labels and fields can
  change. `mood = 'happy'` compares the member and is accepted.
- A constant is fixed when the index is created. `WHERE at >= '2024-01-01'`,
  created in the time zone `Europe/Berlin`, always means
  `2023-12-31 23:00:00+00`. `'now'` and `'today'` are fixed the same way.
- A query uses the index only if its own constant means the same instant in its
  own session. Otherwise it reads the rows another way. `ON CONFLICT ... WHERE`
  infers the index by the same rule, or fails with `42P10`.
- After `ALTER TYPE` changes an enum, no query uses an index whose expression or
  condition has a constant of that enum, and `ON CONFLICT ... WHERE` does not
  infer it. A unique index stays enforced. Create the index again.

`ALTER TABLE ... ALTER COLUMN ... TYPE` gives each index that computes with the
column the definition that a new index would have, in the same transaction as the
type. `v + 1` becomes a `BIGINT` addition when `v` becomes a `BIGINT`, and `abs(v)`
is no longer limited to an `INT`. A cast in the statement stays, unless Cassie
would have added the same one, as in `abs(v)::int` over an `INT`. The statement
checks the indexes and computes every new key before it changes a row. It fails
with `42P17` if an index would depend on the session with the new type, with the
error of the expression if the new type or a new value does not fit it, and with
`0A000` if a unique index would get `JSONB` keys (drop the index, alter the
column, and create the index again).

### Indexes of earlier versions

Earlier versions computed these keys from stored text, treated a failed
expression as NULL, and followed the session of each write. The keys can be
wrong, and nothing in them shows it. The definition of a scalar index with an
expression or a condition therefore has `definition_semantics_version` 2. A
lower version marks the index as outdated. No layout marker changes. Earlier
versions refuse to use a definition with version 2.

Some values of version 2 are computed otherwise now. `concat` wrote a `BOOLEAN`
as `true` or `false`, and `JSONB` without PostgreSQL's spacing. `concat` and
`||` wrote very large and very small `DOUBLE PRECISION` values without an
exponent. `@>`, `<@` and `&&` did not find `1.0` and `1.00` equal. A definition
of version 2 with one of these in its expression or condition is therefore
outdated too, and the rebuilt one has version 3, which earlier versions refuse.
The kind of a column is not looked at, so an index on `||` over two text columns
is rebuilt as well. `@>`, `<@` and `&&` beside a constant `JSONB`, network or
range value do not count. Every other version 2 index is current, and startup
reads no rows for it. Two rows with different values before can have one value
now, such as `('', true)` and `('t', NULL)` under `concat(a, b)`; a unique index
over them cannot be rebuilt.

Stored values that are not keys of an index stay as they were written: the rows
of a materialized view, projection or rollup until it is computed again, and the
text that a column default stored. A `json[]` or `jsonb[]` value that an earlier
version wrote can hold each document as a string. It is not equal to the same
documents written now; write the value again.

An outdated index is never read, and no write maintains it. `pg_index` shows it
as neither valid nor ready. Startup rebuilds each one from the stored rows
before a client can connect. The rebuild of a version 2 index keeps its stored
expression and computes the keys again. That of an older one

- follows a column that was renamed while the expression kept the old name,
- fixes constants in UTC, as earlier versions evaluated them.

Every rebuild writes the new keys under a new storage id and publishes the
definition last. An interrupted rebuild starts again at the next start. Keys
that it left behind are never read, but they take space.

The server also starts if an index cannot be rebuilt: because the rows hold
duplicates or a value without a key, because its expression is refused now, or
because it names a column that no longer exists. The log names the index and the reason at each start.
Then

- a non-unique index stays unused,
- a unique index cannot tell whether a new row repeats a key. `INSERT`,
  `UPDATE`, upserts and `COPY` into its table fail with `55000`, and the error
  names the index. So does the replay of a batch with new or changed rows, which
  records nothing and can be repeated later. `SELECT` and `DELETE` keep working.

Remove the duplicates and run `REINDEX INDEX`, which reports `23505`, `42P17` or
`42703` as long as the cause remains, or run `DROP INDEX`.

`CREATE TABLE ... (LIKE ... INCLUDING INDEXES)` and the refresh of a materialized
view give the copy a current definition, or fail with the same errors. A
restored database keeps its outdated indexes, which the log names, until the
next start rebuilds them.

One case cannot be detected: an earlier version could change an expression to
another existing column when a column with the same name in another case was
renamed. Drop such an index and create it again.

## Full-Text Indexes

Full-text indexes support named analyzer options.

```sql
CREATE INDEX ON documents USING fulltext (body)
WITH (analyzer = standard, stop_words = none, accent_folding = true);
```

Supported options:

- `analyzer = standard`
- `analyzer = simple`
- `tokenizer = standard`
- `tokenizer = whitespace`
- `case_folding = true|false`
- `stop_words = english|none`
- `stemming = none|english`
- `synonyms = 'car,auto;tv,television'` (symmetric groups; see [index DDL contract](index-ddl-contract.md))
- `accent_folding = true|false`

Analyzer options are persisted and used by indexing, `search()`, `search_score()`, snippets, BM25 statistics, rebuild scans, and cached full-text scoring metadata.

`search()`, `search_score()` and `snippet()` take an optional third argument selecting the query
syntax: `'terms'` (the default, any-token matching) or `'query'`, which adds quoted phrases with
optional slop, `word*` prefixes, `word~` single-edit typo matching, `OR`, `-`/`NOT` exclusion and
parentheses, with bounded expansion limits and `22023`/`54000` diagnostics. See the
[full-text query contract](fulltext-query-contract.md).

## Vector Indexes

Vector indexes support Cassie vector search and pgvector-style operator surfaces.

```sql
CREATE INDEX ON documents USING vector (embedding)
WITH (source_field = body, metric = l2, index_type = hnsw, m = 16, ef_construction = 64, ef_search = 40);
```

A write that gives a row a text in `source_field` but no vector asks the embedding provider for the
vector. A statement asks for the texts of all its rows together, and the provider divides them into
requests of its batch size. The statement first runs once to find the texts, gives its write locks
back during the request, and then runs again, so other sessions can write to the table in the
meantime. A text that another session changed during the request is requested again. After four such
rounds the statement requests the rest while it holds the locks. A failed or canceled request
publishes nothing. `COPY` does this for each of its batches and `CREATE INDEX` for the rows that
exist already. Volatile functions such as `random()` run once in each round; sequence values are kept.

Supported option families:

- `index_type = bruteforce|hnsw|ivfflat`
- `metric = cosine|l2|dot`
- HNSW tuning options such as `m`, `ef_construction`, and `ef_search`.
- IVFFlat options such as `lists`, `probes`, `training_sample_size`, and `training_seed`.

SQL and REST vector-index creation use the same option normalization and validation. REST index
responses include the normalized `index_type`.

Guarantees:

- Candidate paths must verify exact score or distance ordering before returning results when required by the selected algorithm.
- Metric and dimension mismatches must produce deterministic errors or fallback behavior.
- EXPLAIN and metrics should expose index use and fallback reasons where relevant.
- `ORDER BY <vector> <-> <query> LIMIT n` uses an ANN index for each select list, `*` included, and
  `EXPLAIN` gives the index or the reason for the exact scan as `vector_ann`. Descending orders and
  `NULLS FIRST` are answered by an exact scan.

Current HNSW support:

- Cassie persists and hydrates deterministic HNSW graph state in a vector-index state record
  alongside immutable index metadata. Changed collection batches commit normalized-vector sidecars
  and graph state together.
- Compatible unfiltered top-k vector-distance searches use the graph candidate path, then fetch row
  vectors and re-rank exactly before returning SQL or REST-visible rows.
- Document writes and deletes refresh graph state for affected collections under a per-collection
  write gate. HNSW implements the declared candidate-selection and source-row reranking
  contract. Missing, stale, incompatible, empty or unsupported graph shapes fall back to the
  exact row/vector path with a deterministic fallback reason. Exact candidate reranking does
  not promise globally exact ANN top-k; recall evidence remains a separate contract.

Current IVFFlat support:

- Cassie persists and hydrates IVFFlat metadata/options plus deterministic training state.
  Changed collection batches commit normalized-vector sidecars and training state together.
- SQL and REST top-k searches over compatible L2 vector-distance shapes probe trained lists, then
  fetch row vectors and re-rank exactly before returning visible rows.
- Document writes and deletes move the changed rows between the IVFFlat lists. The index is
  trained again as the table grows; see
  [IVFFlat write maintenance](vector-index-publication.md#ivfflat-write-maintenance). IVFFlat
  implements the declared candidate-selection and source-row reranking contract;
  unsupported shapes fall back to the exact row/vector path. Candidate exhaustion, resource
  bounds and recall retain their [Performance Contracts](performance-contracts.md) requirements.

## Legacy Graph Adjacency Sidecars

`CREATE GRAPH`, its fixed node and edge backing tables, its adjacency sidecars and the
`graph_neighbors`, `graph_expand` and `graph_shortest_path` table functions were removed in
v0.6.0 without conversion or a compatibility window. Mapped property graphs
(`CREATE PROPERTY GRAPH` and `GRAPH_TABLE`) replace them and keep no derived state; see the
[v0.6 graph contract](graph-v060-contract.md). A store that still holds legacy graph definitions
or adjacency entries has them deleted at startup; the former backing tables remain ordinary
tables that a property graph may map.

## Time-Series Indexes

Time-series indexes declare a timestamp field for range-oriented planning.

```sql
CREATE INDEX idx_events_created_at
ON events USING time_series (created_at)
WITH (bucket_width = '1 hour', partition_by = tenant_id);
```

Current guarantee:

- Parser, binder, catalog metadata, restart hydration, and EXPLAIN planner selection are supported for timestamp range predicates.
- EXPLAIN includes selected bucket width, partition fields, and range-filter diagnostics for selected time-series indexes.
- Bucket-native membership is persisted in the owning per-database Midge family under the `cassie-midge-layout-v1-0.1.0` time-series family. The canonical format and access-path requirements live in [Performance Contracts](performance-contracts.md).
- Bucket-native hits load authoritative row blobs and then run the normal filter, sort, and projection path, so bucket metadata is a candidate accelerator rather than the source of truth.
- Row-backed time-series range execution remains the correctness fallback when planner proof selects a time-series index but bucket-native data is missing, corrupt, or unsupported.
- Runtime metrics expose bucket-native hits, selected scans, rows, scanned buckets, skipped buckets, last index, and fallback reasons.
- Insert/update/delete/restart correctness is preserved because row blobs remain authoritative.
- Every non-NULL timestamp has an entry, so a range returns the same rows as the table: BC years,
  years after 9999, and `infinity` and `-infinity`, which are buckets of their own at the two ends.
- A range on the timestamp limits the buckets that are read. A query that names no partition reads
  every partition within the range. A constant that each session could read differently, such as a
  `timestamptz` without a zone, does not limit them.
- An index read that does not fit in the query memory budget leaves the query to the row paths,
  which can filter and limit without holding every row of the range. An index that is not in use
  does the same: the query runs as if there were no index.
- Startup and database restore rebuild an index that lacks an entry for a row. An index that they
  cannot rebuild stays unused until it is dropped and created again.
- Retention enforcement uses normal document deletion, refreshes source rollups, and marks dependent materialized projections stale for re-verification.
- The indexed field must be a timestamp, and unsupported unique, partial, expression, or INCLUDE forms are rejected.

Current limitation:

- Time-series index DDL accepts positive integer minute(s), hour(s) or day(s) bucket widths
  interpreted as fixed UTC durations. Second, week, month, calendar-aware, local-time,
  daylight-saving, zero, negative and malformed widths are rejected; they are not accepted
  as index metadata for fallback. Missing, stale, corrupt, interrupted or unsupported derived
  artifacts for an otherwise supported index fall back atomically to authoritative rows.
  Unsupported index DDL and supported-index artifact fallback are separate outcomes. This
  index-width restriction does not expand or narrow the scalar `time_bucket` or rollup contracts.

Calendar-local dashboard grouping remains query composition over existing SQL functions; it
does not add calendar-aware index metadata. The prepared day and month templates, bind contract,
gap-fill behavior, and output limits are documented in
[Time-series calendar dashboards](time-series-calendar-dashboards.md).

## Column-Batch Indexes

Column-batch indexes are optional analytical acceleration.

```sql
CREATE INDEX idx_applications_column
ON applications USING column (status, created_at, amount)
WITH (segment_size = 1024);
```

Supported behavior:

- Column batches are rebuilt from row blobs.
- Segment summaries prune covered equality, range, `IS NULL`, and `IS NOT NULL` predicates.
- Covered projected scans can avoid row fetches.
- Summary metadata can accelerate eligible unfiltered, non-grouped `count`, `sum`, `avg`, `min`, and `max`.
- Query execution falls back to row scans for correctness.
- EXPLAIN reports `column_batch_index=<name>` for eligible covered scans and `aggregate_acceleration=true` for eligible summary aggregates.
- Runtime metrics expose scan, fallback, byte, segment, decoded-column, and aggregate-acceleration counters.

## Retention Policies

Retention policies delete expired rows through explicit deterministic enforcement.

```sql
CREATE RETENTION POLICY events_retention
ON events USING event_at
RETAIN FOR '7 days';

ENFORCE RETENTION POLICY events_retention AT '2026-01-10T00:00:00Z';
```

Supported behavior:

- Policy metadata persists and hydrates after restart.
- `ALTER RETENTION POLICY ... RETAIN FOR ...` updates the retained duration.
- Enforcement deletes rows older than `AT - duration` and skips missing or invalid timestamps with diagnostics.
- A scheduled run (`DUE AT`) finds the expired rows through a time-series index on the policy's timestamp column when there is one, and reads no other rows. Rows without a timestamp are not in the index, so such a run does not count them as skipped. Without a usable index, and after a batch in which foreign keys keep most of the rows, the run scans the table.
- Row blobs remain authoritative; deletion uses the normal document cleanup path so dependent index/vector/column state is refreshed.
- `pg_catalog.pg_retention_policies` and runtime metrics expose state, deletes, skips, and errors.

## Constraint Behavior

Constraints are correctness gates for projection state.

Required behavior:

- Validation runs before writes become visible.
- Validation failures must not partially mutate row blobs or indexes.
- Constraint metadata must persist and hydrate after restart.
- Constraint errors visible through pgwire should map to deterministic SQLSTATE-style responses.

Compatibility notes:

- Primary key, unique, not-null, check, and default behavior should stay PostgreSQL-like for supported syntax.
- `DROP COLUMN` removes [every rule of the column](feature-support.md#column-dependency-cascades).
- Foreign key and generated-column behavior should be documented with explicit limits because Cassie is a projection/read-model database, not a full OLTP PostgreSQL replacement.

`ALTER TABLE ONLY <table> ADD CONSTRAINT ...` applies the supported
`ADD CONSTRAINT` action to the named table through the same validation and
enforcement path as `ALTER TABLE <table> ADD CONSTRAINT ...`.

CHECK constraints:

- A CHECK is any boolean expression over the columns of its row: comparisons of columns, `AND`, `OR`, `NOT`, `IN`, `BETWEEN`, `CASE`, casts and built-in functions. It is evaluated with the whole new row on every write, also when the write changes only one of its columns. A result of NULL accepts the row. Aggregates are refused with `42803`, window functions with `42P20` and an unknown column with `42703`. Subqueries, functions that depend on the clock, the session or a sequence, user-defined functions and a rule that reads no column are refused with `0A000`; PostgreSQL accepts all of these but the subquery. In `CREATE TABLE`, the CHECK of a column has to read that column (`0A000`); write a rule about other columns as a CHECK of the table.
- A CHECK over several columns is called `<table>_check` when it has no name. `RENAME COLUMN` and `ALTER COLUMN ... TYPE` keep it, and `DROP COLUMN` of any column that it reads removes it, as in PostgreSQL. `pg_get_constraintdef` writes the rule without the casts that PostgreSQL adds.
- A column can have several CHECKs, declared on the column, as table constraints, by `ALTER TABLE ... ADD [CONSTRAINT name] CHECK` or by `ADD COLUMN`. Each one is listed and applied to every written row. An unnamed CHECK is called `<table>_<column>_check`, and a further one of the same column `<table>_<column>_check1`, `2` and so on. A declared name that another constraint of the table has is refused with `42710`. Names of CHECKs and foreign keys that differ only in case are different names, as in PostgreSQL. UNIQUE and PRIMARY KEY names are names of indexes, which Cassie compares without regard to case.
- A CHECK may cast its column. A cast that depends on the session, such as text or `TIMESTAMP` to `TIMESTAMPTZ`, is accepted and uses the time zone of the session that writes the row, as in PostgreSQL; a constant in the rule keeps the instant it had when the rule was declared. Rows that are stored already are not checked again when another session uses another zone.
- `DROP CONSTRAINT` removes the named CHECK only. `DROP COLUMN` removes every CHECK of the column. The name is compared exactly. Older versions stored an unquoted name with its capitals, so a name that differs only in case is also found when it is the only one, where PostgreSQL answers `42704`. `DROP COLUMN` removes every CHECK of the column.
- Earlier versions could leave a CHECK under a name that its column no longer had. At startup a CHECK whose column differs only in case is pointed at that column. Any other CHECK that names no column is reported in the log with its table and constraint name; remove it with `ALTER TABLE <table> DROP CONSTRAINT <name>` and add it again for the right column. An index that an earlier rename moved to another existing column cannot be detected: compare `SELECT indexname, indexdef FROM pg_indexes WHERE tablename = '<table>'` with the columns you meant to index, then `DROP INDEX <name>` and `CREATE INDEX` it again.
- The first unnamed CHECK of a column is named after the current table and column names, so a rename changes its name, where PostgreSQL keeps it.
- A column holds one UNIQUE constraint. In `CREATE TABLE`, a repeated one is the same constraint under its first name, as in PostgreSQL. `ALTER TABLE ... ADD CONSTRAINT name UNIQUE` on a column that has one under another name is refused with `0A000`, where PostgreSQL adds a second constraint.
- An unnamed UNIQUE of one column is called `<table>_<column>_unique` when `CREATE TABLE` or `ADD COLUMN` declares it, where PostgreSQL uses `_key`. `ALTER TABLE ... ADD UNIQUE`, `ADD CHECK` and `ADD FOREIGN KEY` use [PostgreSQL's names](feature-support.md#column-actions). `DROP CONSTRAINT` and `RENAME CONSTRAINT` find an unnamed primary key as `<table>_pkey`.

Multi-column UNIQUE constraints:

- `UNIQUE (a, b)` and `CONSTRAINT name UNIQUE (a, b)` reject a row only when the whole tuple `(a, b)` already exists. A row that shares only one of the columns is accepted, and a tuple that contains a NULL never conflicts. An unnamed constraint is named `<table>_<a>_<b>_key`, as in PostgreSQL.
- The constraint is enforced through a unique scalar index with the constraint's name, created by `CREATE TABLE` or `ALTER TABLE ... ADD CONSTRAINT`. Adding the constraint fails if existing rows repeat a tuple. `DROP CONSTRAINT` drops the index. `DROP INDEX` on the backing index is refused. `DROP COLUMN` on one of its columns, or on a column in its `INCLUDE` list, drops the whole constraint.
- `ON CONFLICT (a, b)` uses the constraint as its arbiter, with the target columns in any order.
- A column can belong to several UNIQUE constraints and to the primary key, for example `a INT UNIQUE` together with `UNIQUE (a, b)`. Each constraint is enforced and listed in `pg_constraint`.
- Builds before the fix of [#2417](https://github.com/cntryl/cassie/issues/2417) dropped the constraint of a single quoted column when a multi-column UNIQUE named it too, so such a table can hold duplicates. `SELECT "Code", count(*) FROM t GROUP BY "Code" HAVING count(*) > 1` finds them. Delete or change the extra rows, for example with `DELETE FROM t WHERE id NOT IN (SELECT min(id) FROM t GROUP BY "Code")`, and then add the constraint: `ALTER TABLE t ADD CONSTRAINT t_code UNIQUE ("Code")`. The last statement fails with `23505` while duplicates are left.

Foreign key DDL lifecycle:

- Constraint column lists match declared columns without regard to ASCII case and are stored with the declared spelling.
- `REFERENCES table [(column)] [MATCH SIMPLE] [ON DELETE action] [ON UPDATE action]` on a column and `FOREIGN KEY (column) REFERENCES ...` on a table create the same constraint. Without a column list the primary key of the referenced table is used; a table without one is refused with `42704`, and one whose primary key has another number of columns with `42830`. `MATCH FULL` and `MATCH PARTIAL` are refused with `0A000`. `NOT DEFERRABLE` and `INITIALLY IMMEDIATE` are accepted as the default immediate check. Evidence: [`should_accept_the_default_constraint_clauses_in_every_place`](../crates/cassie-e2e/tests/catalog_security/issues/catalogs.rs).
- A foreign key can join several columns: `FOREIGN KEY (a, b) REFERENCES t (x, y)`. The referenced columns must be exactly those of a primary key, a UNIQUE constraint or a unique index without a predicate, in any order. A row with a NULL in one of the columns is not checked (`MATCH SIMPLE`). An action changes all columns of the key: `CASCADE` stores the parent's new values, `SET NULL` a NULL in each and `SET DEFAULT` each column's default. Dropping one of the referencing columns removes the key. Evidence: [`should_enforce_a_foreign_key_over_two_columns_with_its_actions`](../crates/cassie-e2e/tests/sql_mutations/issues/foreign_key_forms.rs).
- A `DEFERRABLE` foreign key can be checked at COMMIT: from the start with `INITIALLY DEFERRED`, or after `SET CONSTRAINTS {ALL | name, ...} DEFERRED`, which lasts until the transaction ends or a savepoint before it is restored. COMMIT then returns `23503` and rolls back when a parent is missing. `SET CONSTRAINTS ... IMMEDIATE` checks the rows written so far. `CASCADE`, `SET NULL`, `SET DEFAULT` and `RESTRICT` still act at once. A statement outside a transaction is checked when it ends. PostgreSQL refuses `ALTER TABLE` and `TRUNCATE` of a table with pending checks (`55006`); Cassie runs them and checks the rows that are left.
- `ALTER TABLE ... ADD CONSTRAINT ... FOREIGN KEY ... NOT VALID` skips the rows that the table has. New rows, and rows whose referencing columns change, are checked. `ALTER TABLE ... VALIDATE CONSTRAINT` checks the rest: it returns `23503` while a row lacks its parent, and otherwise sets `pg_constraint.convalidated`. `NOT VALID` on a CHECK is refused with `0A000`. A transaction may give a row back the unchecked value that it had when the transaction began; PostgreSQL refuses that.
- The two columns of a foreign key may have different types that compare, and values are compared as the referenced type. A `TIMESTAMP` or `TIMESTAMPTZ` refers to a `DATE` only at midnight. PostgreSQL uses the session's time zone to compare a `TIMESTAMPTZ` with a `DATE` or `TIMESTAMP`; Cassie uses UTC, so that the same rows always refer to each other.
- `ALTER TABLE ... ADD CONSTRAINT ... REFERENCES` resolves the referenced relation through `search_path` exactly as `CREATE TABLE` does.
- A column can have several foreign keys, declared on the column, as table constraints, by `ADD CONSTRAINT` or by `ADD COLUMN`. Each one is listed, checked and runs its own actions. An unnamed key is called `<table>_<column>_foreign_key`, or `<table>_<column>_fkey` when `ALTER TABLE ... ADD FOREIGN KEY` declares it, and a further one of the same column `<table>_<column>_foreign_key1`, `2` and so on. A name that another foreign key of the table has is refused with `42710`. Declaring the same key again (same referenced column and actions, without another name) changes nothing, where PostgreSQL adds a second constraint.
- `ALTER TABLE ... RENAME TO` and `ALTER TABLE ... RENAME COLUMN` carry every foreign key that references the renamed table or column.
- `ALTER TABLE ... DROP COLUMN` is refused while a foreign key on another column references the dropped column; a foreign key declared on the dropped column is removed with it.
- `DROP TABLE` is refused while a foreign key on another table references the table. `DROP TABLE ... CASCADE` removes those inbound foreign-key constraints while retaining the referencing tables and their rows. Rollback restores the constraint, and a committed cascade remains effective after local-storage restart; a table's self-referencing foreign key is dropped with its table. Evidence: [`should_restore_inbound_foreign_key_after_table_cascade_rollback`](../tests/sql_mutations/constraints/foreign_keys/foreign_key_ddl_lifecycle.rs) and [`should_preserve_inbound_foreign_key_removal_after_table_cascade_restart`](../tests/sql_mutations/constraints/foreign_keys/foreign_key_ddl_lifecycle.rs).
- Foreign key violations name the constraint as declared, or as generated when it is unnamed, matching `information_schema.table_constraints`.

## Benchmark Expectations

Production deployment claims for performance-sensitive index work require benchmark or metrics evidence.

| Area | Good | Excellent |
| --- | --- | --- |
| Primary-key point lookup | `<200 us` | `<100 us` |
| Indexed filter 10k | `<700 us` | `<400 us` |
| Range query 10k | `<800 us` | `<600 us` |
| Covering indexed query 10k | `<500 us` | `<300 us` |
| Upsert with index maintenance | `<750 us` | `<500 us` |
| Delete with index maintenance | `<750 us` | `<500 us` |
| Index rebuild 10k | `<8 ms` | `<5 ms` |

## Generated Columns

`GENERATED ALWAYS AS (expression) STORED` in `CREATE TABLE` and `ALTER TABLE ... ADD COLUMN`
computes a column from the other columns of its row (#2576). Every write computes it again:
`INSERT`, `UPDATE`, `ON CONFLICT DO UPDATE`, `MERGE`, `COPY`, the actions of foreign keys, the REST
document API and event replay. Heap and columnar tables behave alike. The value takes part in
constraints, unique and secondary indexes and foreign keys as that of any column.

- A statement may give the column only `DEFAULT`; anything else fails with `428C9`, also with
  `OVERRIDING SYSTEM VALUE`. A replayed event or a REST document that holds a value for it gets
  the computed one instead.
- `COPY` leaves the column out, in both directions, and refuses to name it (`42P10`).
- The expression follows the rules of PostgreSQL: it reads only ordinary columns of the row
  (`42P17` for another generated column), calls no aggregate (`42803`) and nothing whose value
  changes between statements or with a setting (`42P17`), and has a type that can be assigned to
  the column (`42804`).
- A column that it reads cannot change its type (`0A000`) and is dropped only with `CASCADE`, which
  drops the generated column too (`2BP01` without it). A rename is followed.
- `ALTER COLUMN ... DROP EXPRESSION [IF EXISTS]` makes it an ordinary column with its values.
- `CREATE TABLE ... LIKE ... INCLUDING GENERATED` copies the expression.
- `pg_attribute.attgenerated`, `pg_attrdef` and `information_schema.columns` describe it.

**Limits:** `VIRTUAL` columns, which PostgreSQL also creates when `STORED` is left out,
`SET EXPRESSION`, a change of the column's own type and user-defined functions in the expression
are refused. A version of Cassie without generated columns does not start on a data directory that
holds one: it reports `unknown persisted definition semantics version 2`.
