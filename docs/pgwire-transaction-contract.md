# PostgreSQL wire transaction boundaries

Status: implemented finite contract for [#755](https://github.com/cntryl/cassie/issues/755),
with the focused acceptance owners below. Exact-revision repository validation
and adversarial review are recorded in its completing PR. This document does not claim
PostgreSQL server parity. The prerequisite #751 is closed. Selection authority:
[bounded profile](https://github.com/cntryl/cassie/issues/755#issuecomment-5982444561)
and [atomic handoff](https://github.com/cntryl/cassie/issues/755#issuecomment-5994029199).

The initial sections record the completed #755 baseline; later sections describe
the selected v0.2 extensions and their qualification status. References to Midge
0.5.1 in those historical checkpoints describe the dependency at that time.
The combined #1184 candidate uses published Midge 0.5.2 and requires a new gate.

## Operation boundaries

Classify parsed statements using existing transaction eligibility, rather than
leading keywords. Parse the entire Simple Query before executing its first
statement; bind and authorize each statement at its turn against current state.
The existing Midge mutation stage remains the sole transaction storage owner.
READ COMMITTED is supported; unsupported isolation remains rejected.

For one statement, Simple Query preflight may share the immutable parsed
statement from the existing bounded statement cache through classification
and dispatch. The worker independently resolves the SQL in its current type
context after admission. Preflight holds no execution authority and its view
ends with the message. Batches keep their own parses, including errors deferred
until a preceding statement creates a name.

Temporary-table handling reads creation details and the read-only classification
before handing the parsed statement to execution. This preserves the distinction
between a plain SELECT and a SELECT with a CTE for transaction cleanup. SELECT
has no statement notice in either protocol.

| Operation | Selected boundary |
| --- | --- |
| Supported reads and DML | One implicit transaction per Simple Query or extended segment through Sync. |
| Transaction controls | Explicit BEGIN persists across Query and Sync; controls follow the origin table below. |
| Selected schema/table/scalar-index DDL | Explicit transactions only. The session reads its staged objects; commit publishes them atomically with row writes. See the #833 extension below. |
| Other DDL/catalog operations | Several statements in one Simple Query run in one implicit transaction, schema statements included (#2531), and commit together at its end. A syntax error in any statement refuses the message before the first runs. A statement that cannot run in a transaction fails there and undoes the others: `CREATE`/`DROP DATABASE` with `25001`, roles, functions, procedures and other forms without a transactional path with `0A000`, which names the statement. `COPY`, `BACKUP` and `RESTORE` need a Query of their own. A `BEGIN` in the message makes the statements before it part of its block. Extended standalone DDL must be the first Execute after Sync; require Sync before another Execute. |
| Table COPY FROM STDIN | Preserve the existing single-statement Simple Query streaming path, atomic application when idle, and staging in an explicit transaction. Under REPEATABLE READ, COPY into a published table dropped and recreated with the same name in that transaction returns `0A000` before CopyInResponse and leaves the explicit transaction failed until rollback. READ COMMITTED replacement, new transaction-owned names, and unchanged published targets retain their selected behavior. See the [2026-11-09 decision](transaction-owned-copy-2026-11-06.md#2026-11-09-recreated-published-targets-under-repeatable-read). Extended COPY remains unsupported. |
| Database BACKUP/RESTORE | Preserve authorization ordering and idle-only standalone image operations. |
| Parse/Bind/Describe/Close | Preparation alone does not create a mutation transaction. Bound portals still belong to the current segment or explicit transaction. |

Table COPY and database images mixed with other Simple Query statements reject
with `0A000` before execution and without entering copy mode. The generic SQL COPY
guard does not replace the dedicated wire COPY handler. Preserve its 16 MiB
buffer limit, ignored Flush/Sync during copy-in, and late-frame recovery.
The aggregate bound covers all `CopyData` frames in one stream; exact-limit and
one-byte-over boundary evidence is in
[`payload_limit_tests.rs`](../src/pgwire/connection/copy/payload_limit_tests.rs).
`CancelRequest` wakes an idle `COPY FROM STDIN` read and returns SQLSTATE `57014`
without waiting for another frontend frame. An implicit COPY returns to ReadyForQuery
with status `I`; cancellation inside an explicit transaction returns status `E`.
Late `CopyData`, `CopyDone`, and `CopyFail` messages are discarded, after which an
explicit transaction can be rolled back and the connection can continue querying.
Cancellation interrupts while the handler waits for the next frontend tag. After
consuming a tag, the handler finishes that frame before applying cancellation, so
dropping a read cannot lose the rest of a partially received frame.
COPY scalar input preserves the selected type parser's diagnostics: malformed
integer, FLOAT8, Boolean, NUMERIC, JSON/JSONB and OID input reports `22P02`,
and integer/FLOAT8 range errors report `22003`. CSV row-width mismatch and
unterminated quoting report `22P04`. A failed batch publishes none of its earlier
rows, emits no successful command tag, and returns to the appropriate ready
state. Focused probes are in
[`errors.rs`](../tests/compatibility/lifecycle/copy/from_stdin/errors.rs).

An explicit-transaction COPY keeps result-cache data epoch, column-batch
generation, cardinality metadata, projections and rollup freshness unchanged
until commit; the session's own staged writes make rollup-backed reads bypass a
rollup without publishing global staleness. COMMIT runs the shared INSERT
publication finishing path, and ROLLBACK discards only staged rows and leaves
those publication artifacts at their prior state. Cardinality metadata has no
PostgreSQL catalog/public SQL representation: `pg_catalog` lists statistics
does not expose planner cardinality state, so the rollback invariant is
source-backed and verified against the internal hydrated catalog snapshot while
rows, cache hits, column batches, projection state and rollup state are checked
through public reads.

No extended COPY, distributed transactions, new isolation levels, or persistent
transaction format is introduced.

## Selected READ COMMITTED unique-owner wait slice (#819, #1465 and #1500)

The scoped runtime increment for [#819](https://github.com/cntryl/cassie/issues/819)
tracks non-null values from single-column PRIMARY KEY and UNIQUE constraints
staged by plain SQL `INSERT`, `UPDATE`, `DELETE`, and `MERGE` in an explicit READ
COMMITTED transaction. A competing plain SQL `INSERT` for the same key waits
until its owner commits, rolls back, disconnects, or rolls back to a savepoint
that removed the staged value. JSONB keys use exact JSONB equality when claiming
ownership and checking for duplicates, including equivalent numeric spellings
within nested documents. `UPDATE` and `MERGE` claim both pre-write and
staged post-write unique values; `DELETE` and `MERGE`-delete retain the
pre-write values until the transaction resolves. The claim is made after the
statement batch is prepared and before it is published. The waiter releases
collection write gates, its query worker and its shared catalog publication
guard [while waiting](#what-a-waiting-statement-holds-2069), then rechecks every
staged candidate against gated live constraint state before waiting on another
owner or publishing. It returns `40001` when the target table or the domain of
one of its columns changed during the wait. An unrelated schema change does not
affect it, because its rows and its `RETURNING` list are already evaluated. A
committed duplicate returns `23505` without waiting on unrelated unresolved keys. If the owner rolls back, the waiting `INSERT` rechecks the
committed row state and reports a duplicate where it remains; if the owner
commits a removal, the insert may proceed. The waiting `INSERT` does not evaluate
defaults or expressions a second time. Unchanged unique values held by a DML
statement do not block inserts of different values. `INSERT` is the only DML
waiter in this slice. An `UPDATE`, `DELETE`, or `MERGE` that reaches a key owned
by another live transaction returns retryable `40001` before publishing its
prepared statement batch; Cassie does not replay a prepared non-`INSERT` batch
or publish it without a key claim.
Savepoint rollback releases keys acquired after that savepoint and retires an
outgoing wait registered by a statement from the discarded epoch. The stale
statement exits before waiting on the former blocker, while retained keys remain
owned by the restored transaction. Wait registrations are individually fenced so
cleanup from that retired statement cannot clear a newer wait, including one for
the same owner and blocker. Waits honor query cancellation and deadlines.
Detected wait cycles return `40P01`. A statement error, this one included, releases
the row and key claims of an explicit transaction at once, so that waiting sessions
continue before its `ROLLBACK`. Claims made before the last open savepoint stay,
because `ROLLBACK TO` can still return to it.

The next bounded increment extends this ownership protocol to explicit
single-column PRIMARY KEY/UNIQUE `ON CONFLICT (field)` targets with stable
integer, Boolean, text/varchar, UUID or BYTEA key representations and actions
that preserve the arbiter field, on tables without vector indexes. Candidate values, identity and defaults are
prepared once under admitted memory. Waiters release collection gates, honor
cancellation/deadlines, and recheck current READ COMMITTED data before applying
DO NOTHING/DO UPDATE and producing the final RETURNING row. Failed statements
and autocommit completion release their claims; successful explicit writes
retain ownership until their transaction resolves. This increment is selected
for projector idempotency on 2026-10-24. Local probes cover owner commit and rollback,
single evaluation of defaults, cancellation, false action filters, non-arbiter
uniqueness, preservation of earlier transaction keys, and failed multi-row
atomicity in [`upsert_concurrency.rs`](../tests/compatibility/lifecycle/mutations/upsert_concurrency.rs).
This evidence does not qualify the broader transaction contract.

Every `INSERT ... ON CONFLICT DO UPDATE`, whatever its target, also claims an
existing row before it reads that row, as `UPDATE` does, and every unique key of
the rows it wrote before they are published. When another transaction owns one
of them, the statement gives up its own key claims, waits outside the write
gates and starts again from its evaluated rows. Upserts in opposite order
therefore report `40P01` for one of them. An open transaction keeps the row even
when the action's `WHERE` is false, as PostgreSQL does. A REPEATABLE READ
transaction claims the existing row in the same way
([mixed isolation levels](#mixed-isolation-levels-on-one-row-2013)). Of the unique
keys it claims only the selected arbiter: it finds any other key that is taken when
it commits. A new row is not claimed for a plain `CREATE UNIQUE INDEX`, and an
`UPDATE` to a key that another transaction owns reports `40001` instead of waiting.
Evidence is in
[`upsert_row_claims.rs`](../crates/cassie-e2e/tests/sql_mutations/conflicts/upsert_row_claims.rs).

The ownership registry is private and in-memory. This slice does not select
REPEATABLE READ or SERIALIZABLE, and it does not qualify unique indexes,
composite or expression constraints, or wait behavior for UPDATE, MERGE, COPY,
broader `INSERT ... ON CONFLICT` targets, or other write paths. Those obligations remain open
under #819 and its named downstream owners. Focused executable evidence is in
[`transaction_errors.rs`](../tests/sql_mutations/transactions/transaction_errors.rs)
and the completing PR; the implementation does not complete #819.

## Selected READ COMMITTED row-update wait contract (#1464)

The selected fix for [#1464](https://github.com/cntryl/cassie/issues/1464)
extends Cassie’s private in-memory transaction ownership registry to rows
matched by an explicit READ COMMITTED `UPDATE`. Row admission occurs before
the statement acquires the sorted collection write gates. A competing update
waits for the owning transaction to commit, roll back,
disconnect, or release the row through savepoint rollback. The wait is
cancellable and deadline-bounded; cancellation returns SQLSTATE `57014`.

After ownership is acquired, the waiting statement takes a fresh READ COMMITTED
row view and re-evaluates its update expressions against that row.
`UPDATE ... FROM` rechecks each original pair with its statement-start source
tuple. [#1656](https://github.com/cntryl/cassie/issues/1656)

The PostgreSQL 18 interleaving
`A: UPDATE l SET a = 10`, `B: UPDATE l SET b = 20`, `A: COMMIT`, `B: COMMIT`
produces `(1, 10, 20)`, and two overlapping
`UPDATE l SET a = a + 1` statements produce `a = 2`. A row that no concurrent
transaction changed retains the existing staged-payload result.

An autocommit `UPDATE` waits for any transaction that already owns a target row
and holds only a temporary claim for the statement. Its ownerless fast path
rechecks the registry under the collection gates. If an owner has appeared,
the statement releases the gates before entering row admission.
REPEATABLE READ waits for the same owners but does not reapply its statement to a
newer row. [Mixed isolation levels](#mixed-isolation-levels-on-one-row-2013)
describes what follows its wait. Its retained row fence remains the
first-committer-wins check at `COMMIT` and returns SQLSTATE `40001` with
`could not serialize access due to concurrent update`.
A row waiter releases its statement's shared catalog publication guard during
the owner wait. This lets a mixed DDL and DML owner publish its catalog changes
and release the row. The waiter reacquires the guard before checking its
existing admission. It checks current authorization and verifies the physical
target, encoding descriptor, and target constraints and defaults. It also
verifies incoming foreign keys that can affect the requested delete or changed
fields and any child actions they can invoke, the domains of the target's columns
and, for an upsert, the unique indexes among which its arbiter was chosen. A change
of any of them returns SQLSTATE `40001`; a change of other objects does not
([#2119](https://github.com/cntryl/cassie/issues/2119)). If any schema change was
published and the statement still needs a binding it cannot verify, the waiter returns
`40001` too: a subquery, a user function or a catalog function that is evaluated after
the wait, and every write inside a `WITH` clause or a `CALL`. Ordinary cardinality and data-maintenance metadata can change
while another transaction commits, so the waiter tracks binding changes
independently from the general catalog version. The rollup and materialized
projection debt records track data maintenance. Schema recovery journals still
advance the binding revision. Repeating a materialized projection's stale
mark keeps the binding revision when the published predecessor matches and
the update changes only maintenance fields. An initial stale transition
advances it. The statement keeps its original target rows, retained expression
view, and any already materialized source rows throughout the wait. Claiming
those rows also requires the same session transaction owner and savepoint
generation under the registry claim. [#1654](https://github.com/cntryl/cassie/issues/1654)
The registry is Cassie-side and in-memory. The focused update regressions are
`should_preserve_concurrent_read_committed_column_updates` and
`should_apply_overlapping_read_committed_increments_twice`.

### What a waiting statement holds (#2069)

A statement that waits for a row or a unique key of another transaction holds
neither a query worker nor the shared catalog publication guard, because the
owner may need either to end its transaction. It keeps its claims, its memory
reservations and its blocking thread. It still counts in `running_queries`, and
its cancellation and statement timeout still apply.

After the wait, the statement first takes a worker and then the catalog guard,
as a new statement does. A schema change holds a worker while it waits for the
guard, so a statement that holds the guard must not wait for a worker. Woken
statements queue for a worker in the order in which they woke. A freed worker goes
to them and to queued new statements by turns, so many woken statements do not
stall the next statement of the owner. The number of working statements never
exceeds `CASSIE_MAX_QUERY_WORKERS`. A statement that is canceled or times out in
this queue ends without a worker. Evidence is in
[`row_wait_workers.rs`](../crates/cassie-e2e/tests/pgwire_extended/transactions/row_wait_workers.rs).

A replay batch and a REST delete that wait for a row owner hold no query worker.

### Row ownership for DELETE and MERGE

`DELETE` (including `DELETE ... USING`) and `MERGE` use the same row admission as
`UPDATE`, independent of any PRIMARY KEY or UNIQUE constraint, so keyless tables are
covered. An explicit READ COMMITTED statement claims the target rows it matched before
taking collection gates and waits for any other transaction that owns one of them.
It rechecks those target identities against their current committed rows. For
example, a row that becomes eligible while a DELETE waits remains outside that
DELETE's target set. DELETE USING rechecks each original pair with its
statement-start source tuple.

MERGE claims the target rows its `ON` condition matches, or every visible target
row when it has a `WHEN NOT MATCHED BY SOURCE` clause. It rechecks each original
pair with the current target, then starts from the first applicable WHEN clause.
If the current target no longer satisfies the pair's `ON` condition, it can take
`WHEN NOT MATCHED BY SOURCE` before the original source can take
`WHEN NOT MATCHED BY TARGET`. A deleted target leaves only the source action.
A source tuple that started unmatched cannot gain a match during the wait.
These transitions follow [PostgreSQL 18 READ COMMITTED](https://www.postgresql.org/docs/18/transaction-iso.html#XACT-READ-COMMITTED).

Claims are retained until the transaction resolves. An autocommit DELETE or
MERGE uses the same temporary claim and fast-path recheck as autocommit UPDATE.
Focused regressions are in
`crates/cassie-engine/src/app/query_transactions/row_claim_dml_tests.rs`.

### What a write evaluates once (#2251)

A write finds its rows, claims them and then checks them again. The subqueries of
`WHERE`, or of a `MERGE` `ON`, that take nothing from the target rows run once for
the statement, and the check uses the values they returned. A condition that calls
something volatile, such as `nextval`, `random` or a `VOLATILE` function, is not
evaluated again for a row that holds what it held when the statement found it. It
is evaluated again for a row that another transaction changed while the statement
waited, and any other condition is checked for every claimed row. Focused
regressions are in
[`write_condition_once.rs`](../crates/cassie-e2e/tests/sql_mutations/dml/write_condition_once.rs).

### Mixed isolation levels on one row (#2013)

READ COMMITTED and REPEATABLE READ transactions, and autocommit statements, use one
row ownership registry. `UPDATE`, `UPDATE ... FROM`, `DELETE`, `DELETE ... USING`,
`MERGE` and `INSERT ... ON CONFLICT DO UPDATE` claim the rows they change at either
level, and wait while another transaction owns one of them. None of these statements
overwrites a change that another transaction committed, whichever transaction writes
first and whichever commits first.

| First writer, still open | Second writer | First writer commits a change of the row | First writer rolls back |
| --- | --- | --- | --- |
| READ COMMITTED or REPEATABLE READ | READ COMMITTED or autocommit | Reads the committed row again and applies its change to it | Applies its change |
| READ COMMITTED or REPEATABLE READ | REPEATABLE READ | The waiting statement fails with `40001`, except an upsert whose row was deleted | Applies its change to its retained view |

"Reads the committed row again" includes that the row may be gone or may no longer
match: the second writer then leaves it alone, and an upsert inserts its proposed row.
A REPEATABLE READ upsert that waited for a deleted row does the same: it looks for the
conflict again, finds none and inserts its proposed row, as PostgreSQL does.

The statement of a REPEATABLE READ transaction reads its retained view before and after
the wait, so it never sees the other transaction's change. Its filter is evaluated once
for a plain `UPDATE` or `DELETE`. After a wait only the awaited row is compared with the
retained view.

A change that was committed after the snapshot but before the statement ran needs no
wait. `INSERT ... ON CONFLICT` reports an updated row with `40001` at once, and inserts
its proposed row when the row was deleted. `UPDATE`, `DELETE` and `MERGE` report a deleted
row that they would change with `40001` at once, also when they join another table or use a
subquery, and an updated row at `COMMIT`. They skip a row that the same transaction
deleted, for example through `ON DELETE CASCADE`.

Claims have the same life at both levels. They end with `COMMIT`, `ROLLBACK`,
`ROLLBACK TO SAVEPOINT` for rows claimed after the savepoint, and a lost connection. A
wait that is canceled or reaches `statement_timeout` returns `57014` and claims nothing.
A wait cycle returns `40P01` to the statement that closes it, also when the two
transactions use different isolation levels.

A REPEATABLE READ `UPDATE`, `DELETE` or `MERGE` does not claim unique keys.

The child rows that `ON DELETE` and `ON UPDATE` actions change belong to the statement's
transaction in the same way, at every level of the foreign keys
([#2026](https://github.com/cntryl/cassie/issues/2026)). The statement claims them once
it has found them, before it publishes. When another transaction owns one, the statement
waits for it without the write gates and then runs again on the committed rows; the rows
that its `WHERE` or join matched stay the same, but its `SET`, `DEFAULT` and `RETURNING`
expressions are evaluated again, so a sequence can advance twice. A REPEATABLE READ
statement fails with `40001` when the owner committed a change of that child row. An
upsert is the exception: its statement succeeds and its `COMMIT` fails with `40001`. Claims
of child rows end like other row claims, also with `ROLLBACK TO SAVEPOINT`, and a wait
cycle through them returns `40P01`. A REST document delete and a retention enforcement
do not claim child rows: a transaction that holds one of them fails its foreign key check
at `COMMIT` instead. Focused regressions are in
[`referential_row_claims.rs`](../crates/cassie-e2e/tests/sql_mutations/constraints/foreign_keys/referential_row_claims.rs).

Two writes outside SQL follow the rules of an autocommit statement: a REST document
delete and an event replay batch. The delete waits for the owner of its row. The batch
waits for the owners of all its rows and claims them together, so it owns nothing while it
waits. Both wait before they take write gates, and read the current row, and for replay the
checkpoint, after the wait. The wait ends at `CASSIE_QUERY_TIMEOUT_MS`, at the REST
deadline or by cancellation; the write then changes nothing and leaves no claim. REST
ingest only inserts new rows, so it waits for no row.

`COPY ... FROM STDIN` with the `_id` column replaces stored rows, so it claims every `_id`
that it was sent, once it has all input and before it takes write gates. An autocommit
`COPY` claims them together, owns nothing while it waits and releases them when it is done.
In a transaction the claims end like other row claims: a later write of a copied row waits
for the transaction, and a REPEATABLE READ `COPY` fails with `40001` when the owner that it
waited for committed a change. A transaction `COPY` also fails with `40001` when any schema
change was published after it started, because it keeps the catalog that it was bound with.
`COPY` without `_id` only adds rows and claims none, and neither does a transaction for a
table that it created itself.

`ENFORCE RETENTION POLICY` waits for the owners of the rows that it would delete, both with
`AT` and with `DUE AT`. It holds no claim, write gate, catalog lock or query worker while it
waits. Afterwards it reads the policy and the rows again, so it keeps a row that the owner
gave a newer timestamp. A wait that is canceled or times out returns `57014`; nothing is
deleted then, and the policy and its pending window stay as they were.

Focused regressions are in `mixed_isolation_tests.rs`, `unsessioned_row_write_tests.rs` and
`bulk_row_wait_tests.rs` in `crates/cassie-engine/src/app/query_transactions/`, and in
[`row_wait_copy_retention.rs`](../crates/cassie-e2e/tests/pgwire_extended/transactions/row_wait_copy_retention.rs).

## Projector concurrency boundary for v0.1.0

The MVP retains the wait behavior described above. No selected v0.1.0 workflow
requires overlapping conflicting writes on the unqualified key shapes or paths
listed above. The qualified wait applies only where both the owning write and
the competing write meet the documented slice. Otherwise, coordinate all writers
to the affected table, including non-projector and COPY clients, from transaction
start through commit or rollback. The safe default is one writer per affected
table; use finer partitioning only when external coordination guarantees that
all old and new unique keys touched by concurrent transactions are disjoint.
That external coordination is not a claim that broader concurrency is qualified.
Serializing statement submission alone is insufficient. Treat statement success
and RETURNING values as provisional until the transaction commits. An
unqualified competing operation may return before its owner resolves and may
fail at commit.

This operating boundary does not assert that unsupported concurrent cases are
rejected or that their final results are qualified. Scalar-index lifecycle
coverage does not establish concurrent conflict-wait semantics. Wider waits
and snapshot isolation remain open under #819, outside the v0.1.0 milestone.
Representative concurrency qualification remains a v1.0 obligation.

## Selected local-development contract expansion

The table above records the finite #755 wire boundary. The local-development
gate selects the following database-scoped transactional DDL extension under
[#833](https://github.com/cntryl/cassie/issues/833). Its selected runtime slice
is implemented in the current PR; the broader issue acceptance and protocol
qualification remain open:

- SQL materialized-view `ALTER ... RENAME TO` uses the same catalog overlay,
  retaining physical output/version identity and rejecting unsupported stored
  dependency rewrites before mutation.
- Scalar `ALTER INDEX ... RENAME TO` preserves stored identity and renames owning
  key constraints within the same catalog overlay; savepoint/transaction rollback
  restores both names. Storage-parameter SET/RESET retains its existing transaction
  restriction.
- Supported schema, table, and scalar-index CREATE/ALTER/DROP operations stage
  catalog and row changes within the owning Midge database family.
- [#1782](https://github.com/cntryl/cassie/issues/1782) also allows
  `CREATE INDEX ... USING column` on a row table created in the same explicit
  transaction. The table's storage identity must be absent from the transaction's
  original catalog, so replacing a table under its old name qualifies and
  renaming a preexisting table does not. The index definition and initial batch
  manifest stage with the table. Staged row writes commit with the catalog and
  mark the column batches for the ordinary generation-checked refresh. A reader
  uses authoritative rows while a column batch is stale. Transaction and
  savepoint rollback discard the corresponding staged index changes.
- The owning session sees its staged objects and can read or write through them.
  Other sessions see the previous committed catalog and rows until commit.
- Commit publishes catalog changes and staged row writes atomically in that
  family. Rollback discards both. Savepoint rollback restores the catalog and
  row state that existed at the savepoint.
- A failed DDL or constraint check aborts the explicit transaction until
  rollback or rollback to a valid savepoint. Failed changes do not reserve
  relation or index names after recovery.
- Schema/data changes invalidate affected prepared plans and cached results at
  publication. Rolled-back changes never become visible to another session.
- Cross-database transactions, broader isolation levels, and persistent format
  changes remain outside this selected contract.

Focused acceptance includes create/evolve/populate, deliberately failing
migrations and writes, cross-session visibility, savepoint and transaction
rollback, named constraint errors, index contents, and restart readback. Broader
catalog snapshot semantics remain with their existing owners; this contract
does not select full PostgreSQL catalog MVCC.

### Finite DDL statements from #826 and #839

This #833 dependency gate covers only the selected statement forms below. It
does not select full PostgreSQL catalog tuple MVCC or compatibility between
unreleased builds.

From [#826](https://github.com/cntryl/cassie/issues/826), the selected forms are:

- `CREATE TABLE` with selected defaults, `GENERATED ALWAYS AS IDENTITY`,
  `GENERATED BY DEFAULT AS IDENTITY`, or `SERIAL` declarations, and named
  constraints.
- `CREATE TABLE ... LIKE` with the selected `INCLUDING DEFAULTS`,
  `INCLUDING CONSTRAINTS`, `INCLUDING IDENTITY`, `INCLUDING INDEXES`, and
  `INCLUDING ALL` options.
- `CREATE TABLE AS` over `SELECT`, `TABLE`, `VALUES`, or prepared `EXECUTE`,
  with the selected column list, `USING heap`, `WITH DATA`, and `WITH NO DATA`
  forms.
- Selected `CREATE`, `REFRESH`, rename, and `DROP MATERIALIZED VIEW` forms.

From [#839](https://github.com/cntryl/cassie/issues/839), the selected forms are:

- `ALTER TABLE ... ADD COLUMN IF NOT EXISTS`, selected
  `ALTER COLUMN ... TYPE ... USING` conversions, multi-action `ALTER TABLE`,
  column and table rename, `SET SCHEMA`, and `DROP COLUMN ... CASCADE` or
  `RESTRICT`.
- `DROP TABLE`, `DROP VIEW`, and `DROP SCHEMA` with selected name lists,
  `IF EXISTS`, `CASCADE`, or `RESTRICT` forms.
- Primary-key, unique, check, and foreign-key constraint lifecycle forms.

Each accepted operation stages or publishes its selected catalog and row
effects within one Midge database family. Standalone Query/Sync publication and
explicit-transaction staging apply only to statements admitted by the current
wire boundary. Mixed Simple Queries containing DDL/catalog operations and other
statements are rejected before execution, except for the selected table and index
pair described below. Unsupported forms fail before
partial publication. Cross-database atomicity is not claimed.

The finite publication evidence is grouped in
[`transactional_ddl.rs`](../tests/sql_mutations/transactions/transactional_ddl.rs),
[`restart_publication.rs`](../tests/sql_mutations/transactions/restart_publication.rs),
[`ddl_extensions/transactions.rs`](../tests/compatibility/lifecycle/ddl/ddl_extensions/transactions.rs),
and [`truncate_identity_rollback.rs`](../tests/compatibility/lifecycle/sequences/truncate_identity_rollback.rs).
Implicit standalone publication and cancellation admission are covered by
[`query_implicit_ddl/tests.rs`](../src/app/query_implicit_ddl/tests.rs); materialized
refresh cancellation is covered by
[`materialized_view_concurrent_tests.rs`](../src/executor/execution/materialized_view_concurrent_tests.rs).
The finite PostgreSQL 18.6 oracle returned CTAS self-catalog counts `0` for the
created command and `1` on the next command. In one explicit transaction it
returned `nextval` `1`, SERIAL default `2`, IDENTITY default `1`, and four
transaction-owned table/sequence catalog rows before rollback; the created
objects were absent after rollback. These tests and oracle results establish
the selected shared publication paths; they do not close the separate
row-conversion, sequence-lifecycle, or broader catalog-MVCC acceptance owned
by #826, #839, and #819.
#### Qualified `ALTER COLUMN ... TYPE ... USING` conversions

`ALTER COLUMN c TYPE t [USING expression]` evaluates the expression, or without
`USING` the column itself, once per row against the pre-change row, converts each
result to the target type with PostgreSQL's assignment cast, and only then
deletes, retypes and rewrites rows. A type without that cast (`42804`), or a
conversion that fails (`22P02`, `22003`), rejects the whole statement with the
rows and column type unchanged. SQL NULL
stays SQL NULL, including in `JSON` and `JSONB` columns. The conversion is
atomic: it commits or rolls back with its transaction and survives local
restart. Pairs below are the finite qualified set; each is exercised for row
rewrite, NULL preservation, transaction rollback, and the table in
[`using_conversion_pairs.rs`](../tests/sql_mutations/ddl/using_conversion_pairs.rs)
through [`using_conversions.rs`](../tests/sql_mutations/ddl/using_conversions.rs).
Local restart is exercised for a representative subset covering numeric, text,
boolean, timestamp, UUID, JSONB and array targets in one committed and one
rolled-back multi-action `ALTER`. Any pair not listed has no support claim.

| Source type | Target types (USING `c::target` unless noted) |
| --- | --- |
| `INT` | `BIGINT`, `SMALLINT`, `NUMERIC(p,s)`, `TEXT`, `BOOLEAN`, `DOUBLE PRECISION`, `REAL`, `INT` (`c + 1`), `INT[]` (`ARRAY[c]`) |
| `BIGINT`, `SMALLINT` | `INT` |
| `INT[]`, `TEXT[]` | `TEXT` |
| `TEXT` | `INT`, `BIGINT`, `NUMERIC(p,s)`, `BOOLEAN`, `DATE`, `TIMESTAMP`, `TIME`, `INTERVAL`, `JSONB`, `JSON`, `UUID`, `VARCHAR(n)`, `BYTEA` |
| `VARCHAR(n)` | `TEXT` |
| `NUMERIC(p,s)` | `INT`, `TEXT`, `DOUBLE PRECISION` |
| `DOUBLE PRECISION` | `NUMERIC(p,s)`, `INT`, `TEXT` |
| `BOOLEAN` | `TEXT`, `INT` |
| `DATE` | `TEXT`, `TIMESTAMP` |
| `TIMESTAMP` | `DATE`, `TEXT` |
| `TIMESTAMPTZ`, `TIME`, `INTERVAL`, `UUID` | `TEXT` |
| `JSONB` | `TEXT`, `JSON` |
| `JSON` | `JSONB` |

`JSON` columns render the stored document compactly, so `jsonb -> json`
returns `{"a":1}` where PostgreSQL 18.6 preserves `{"a": 1}`. Column-store
tables and every other pair remain outside this release.

#### `DROP VIEW` options

`DROP VIEW [IF EXISTS] name [, ...] [RESTRICT]` is supported. `RESTRICT` is the
default and Cassie does not track dependencies between views. `CASCADE` is not
selected and returns `0A000` before dropping anything. `DROP VIEW` is a
standalone statement: it is not staged in an explicit transaction and the
block rejects it with `0A000`.

The scoped evidence and ordered gate results are in the
[transactional DDL publication qualification](transactional-ddl-publication-qualification-2026-11-11.md).

## Origins and protocol recovery

| State | Visibility and ownership | ReadyForQuery |
| --- | --- | --- |
| Idle | No staged transaction; a preparation-only segment may own portals. | `I` |
| Implicit Simple | Ordered statements share private staged writes until Query completion. | Commit or rollback before `I`. |
| Implicit Extended | Executions share private staged writes until Sync or an accepted Simple Query handoff. | Commit or rollback before `I`. |
| Explicit Active | Staged writes persist across Query/Sync and remain private to the session. | `T` |
| Explicit Failed | Further mutations are prohibited; supported rollback/savepoint recovery remains available. | `E` |
| Standalone Complete | Extended standalone DDL has already completed and is visible. Require Sync before another Execute. | `I` at Sync. |
| Discard until Sync | Recovery marker independent of origin. Implicit work is rolled back promptly; explicit failure remains failed. | Exactly one `I` or `E` at Sync. |

CommandComplete and Flush do not publish implicit writes. Commit precedes a
successful ReadyForQuery. Commit failure emits an error, publishes nothing and
resolves both implicit and explicit ownership to idle, as PostgreSQL ends the
block when COMMIT itself fails; never emit successful ready with an unresolved
commit. Socket loss cannot undo an already completed commit.

Simple Query and standalone Execute retain their active cancellation and deadline
through implicit publication. Sync registers its own controls when it starts an
implicit commit. Cancellation before publication returns SQLSTATE `57014` and
leaves staged changes unpublished. Confirmed publication remains successful.

Accepted sessions observe the shutdown latch before admitting a new frontend
frame. The listener closes admission before waiting for accepted connections
and their workers to finish cleanup. COPY input waits close on shutdown so an
idle sender cannot hold the drain open. One socket reader keeps bounded
look-ahead in frontend order. EOF or reset cancels the active operation on that
backend and wakes any pending frontend read. Backpressure keeps a live peer's
queued bytes in order. On Linux and macOS, TCP read-close or reset remains
observable while the look-ahead buffer waits for capacity, without a second
payload reader. The TLS reader observes TLS close notifications as it processes
records in order.

### Schema setup publication

Standalone wire `CREATE SCHEMA`, non-CTAS `CREATE TABLE`,
`ALTER TABLE` containing only `ADD COLUMN IF NOT EXISTS` actions, scalar
`CREATE INDEX`, `DROP TABLE` and `DROP SCHEMA` serialize catalog staging
and commit on the existing publication guard. This includes allocation of
transactional object identities. The synchronous execution worker releases
the guard before writing completion to the connection. A competing implicit
setup reads the catalog published by its predecessor. Explicit transactions
retain their existing version checks. Other ALTER operations retain staged
execution that allows observers to read the committed catalog while a
conversion is in flight.

A setup takes the publication guard while no statement runs. The first statement
of a REPEATABLE READ transaction waits only for the running statements that may
change something, such as an `INSERT`, a `CALL` or a data-changing `WITH`. It does
not wait for a statement that only reads, and it holds none back
([#2918](https://github.com/cntryl/cassie/issues/2918)). A sequence that a running
`SELECT` advances waits until the snapshot is taken. New
statements are held back for 250 ms, which lets the running ones end and the
waiting one start. A statement that outlasts this time delays only the waiting
one: new statements run beside it until it has ended. Then they are held back
again, for twice as long, up to five seconds. So statements that overlap without
a pause cannot keep a setup waiting forever
([#2001](https://github.com/cntryl/cassie/issues/2001)).

An idle Simple Query may carry exactly two statements: a non-CTAS
`CREATE TABLE` followed by a scalar `CREATE INDEX` on the same normalized
identifier path. Equivalent quoted and unquoted spellings identify the same
path, with case and component boundaries preserved. Cassie stages and validates both under one implicit transaction and
one publication guard. On success it commits before emitting either
completion, then emits both in statement order. Failure before commit
discards the staged table and index. Other messages with schema statements,
and this pair inside an active transaction, take the path of the table above
(#2531). Extended Parse with multiple statements remains refused.

### Selected standalone table publication correction (2026-11-04)

[#1157](https://github.com/cntryl/cassie/issues/1157) selects a bounded correction
for ordinary standalone `CREATE TABLE`, including `IF NOT EXISTS`. Its implicit
catalog snapshot, staging and commit share the existing exclusive catalog
publication guard, with interruption checks while waiting. The guard stays on
the synchronous execution worker and does not cross a network await. Commit
precedes this standalone statement's `CommandComplete` in both Simple Query and
extended execution. `CREATE TABLE AS` keeps its separate existing execution path.
This ownership decision is made at the top-level wire entry. CTAS's internal
table creation and other nested bound operations retain their enclosing owner.
CTAS's `SELECT n` completion retains the affected-row count supplied by the
operator; ordinary result sets and portal pages report their returned-row count.

An unchanged catalog snapshot with no staged storage metadata does not publish,
advance the schema epoch or conflict merely because another session published
unrelated metadata. For genuine transactional DDL, catalog publication checks
the metadata of the database that owns the staged writes, its physical family
identity, and shared authorization dependencies. If another database publishes
first, Cassie checks those dependencies before writing durable changes and
installs only the owning catalog records after commit. For ordinary schema and
table creation and drop, a concurrent change can also commit within the same
database when each change is independent of the other's schema and recorded
collection dependencies. Cassie validates both changes under the publication
gate, composes the transaction's catalog changes over the latest committed
catalog, and installs the result only after the staged storage changes commit.
Collection and namespace directory updates retain other committed memberships.
The durable transaction asserts the latest directory preimages and the original
preimages for individual staged objects.

For [#1919](https://github.com/cntryl/cassie/issues/1919), Cassie reserves
query memory before decoding the collection and namespace directories as
flat JSON lists of strings. Admission covers the input buffers, parser scratch,
ordered sets and their growth, merge copies, replacement bytes and the exact
latest preimage. Both directories must pass admission and validation before
either staged change is replaced. The resulting buffers retain their actual
capacity charge through commit. An insufficient budget still returns `54000`.
The general JSON allowance and the persisted directory format stay unchanged.

For [#1896](https://github.com/cntryl/cassie/issues/1896), two blocks can also
publish in one existing, unchanged schema when both sides independently add
ordinary tables and optional scalar indexes on their own new tables. Cassie
checks all additions since the transaction's base. Tables, primary key indexes
and secondary indexes share a schema-qualified relation namespace. Colliding
or ambiguous names, overlapping catalog keys and reused index OIDs require a
retry, including when a statement specified `IF NOT EXISTS`.

Row writes may target the block's new tables or existing tables whose identity
and definition remain unchanged. The original row commit gates and storage
preimages still apply. For existing tables the staged catalog must be unchanged.
The composed catalog retains live cardinality and ordinary collection projection
maintenance with unchanged collection, projection ID and schema version and no
materialization.

If `ON CONFLICT DO NOTHING` discards the last pending row during commit
of a transaction with staged DDL, Cassie still commits that DDL in its owning
database before reporting success. Published tables and indexes must survive
restart even when the transaction ultimately inserts no rows.

A key that no transaction claims before the insert, such as a composite key
with a `DATE` column or a plain `CREATE UNIQUE INDEX`, can be taken by another
transaction between an upsert and its COMMIT. For
[#2012](https://github.com/cntryl/cassie/issues/2012), a READ COMMITTED COMMIT
then resolves only the proposed rows whose key a committed row holds, and
writes every other row as the transaction last left it:

- The upserts of such a row run again, in their order, on the committed row.
  `DO NOTHING` discards the proposed row. A `DO UPDATE ... WHERE` condition is
  evaluated against the committed row, also when it was false for the proposed
  one. What the transaction read from the proposed row before, including
  `RETURNING` values, stays provisional and is not computed again.
- COMMIT returns `40001` and publishes nothing when repeating the upserts cannot
  give the result of any serial order: another statement or a referential action
  changed the proposed row, the transaction deleted a proposed row or gave it
  another key while its first key was taken and another row has to be repeated,
  a child row refers to the proposed row's key that the committed row does not
  have, or another open transaction owns the committed row. The same holds when
  the action has a subquery and the transaction changed any schema after the
  upsert: names in the subquery may stand for other columns by then.
- For [#2102](https://github.com/cntryl/cassie/issues/2102), a later ordinary
  write after an upsert's `RETURNING` can use a provisional value. An update
  or delete of the same table that matches no rows can also miss the winner,
  even when the upsert has no `RETURNING`. COMMIT
  refuses with `40001` if it would have to repeat such a proposal. Rolling
  back the later statement to a savepoint restores retry eligibility.
- A conflict on a key that no upsert of the row proposed, or that its
  `ON CONFLICT` clause does not name, returns `23505`.
- An upsert can also find the committed row while the transaction still holds
  its own proposal of that key. If its `WHERE` is false for the committed row,
  it returns no row, and COMMIT runs it again after the earlier upserts of the
  key. If it would update the committed row, it returns `40001` at once.

Evidence is in
[`upsert_commit_retry.rs`](../crates/cassie-e2e/tests/sql_mutations/conflicts/upsert_commit_retry.rs).

A staged `TRUNCATE` deletes a range that could include a concurrent insert.
While that deletion is pending, transactional DDL cannot rebase over a change
to the owning database's catalog. Commit returns `40001` whether the truncate
preceded or followed the DDL. This covers both identity modes and `CASCADE`.
Rolling back to a savepoint taken before the truncate restores the earlier
publication eligibility along with the staged rows.

For [#1920](https://github.com/cntryl/cassie/issues/1920), COMMIT publishes
a staged `TRUNCATE` in the session's database in the same storage commit as
the transaction's row writes. This holds when the transaction changed no
catalog, when it has no other writes, and when `ON CONFLICT DO NOTHING`
resolution at commit leaves zero or more pending inserts. An autocommit
`TRUNCATE` likewise publishes in the session's database. Evidence:
[`truncate_publication.rs`](../crates/cassie-e2e/tests/sql_mutations/transactions/truncate_publication.rs).
For [#1921](https://github.com/cntryl/cassie/issues/1921), a pending truncate
never removes a row another session committed after it. Cassie has no
cross-statement table lock, so other writers do not wait as they would for
PostgreSQL's `ACCESS EXCLUSIVE`. Instead, each `TRUNCATE` in an explicit
transaction records the table's committed write generation, and a later
`TRUNCATE` of the same table replaces that record. COMMIT holds the truncated
tables' write gates with its other gates and returns `40001`, publishing
nothing, if any truncated table was written since. Rows committed before the
`TRUNCATE` ran are visible to it and deleted. This applies in both isolation
levels, under `CASCADE`, and in every database. Rolling back to a savepoint
taken before the truncate removes the check. Evidence:
[`truncate_concurrency.rs`](../crates/cassie-e2e/tests/sql_mutations/transactions/truncate_concurrency.rs).
For [#1923](https://github.com/cntryl/cassie/issues/1923), a transaction can
truncate a table and then drop, alter or re-create it. A key the pending
truncate's range already deletes records no committed preimage when later DDL
writes it, because the range deletion itself asserts none. Concurrent row
writes and concurrent DDL on that table still return `40001`.
For [#2598](https://github.com/cntryl/cassie/issues/2598), later statements of
the transaction see none of the deleted rows, in both isolation levels. A
READ COMMITTED statement opens a storage snapshot that applies the range
deletions. A REPEATABLE READ statement keeps the snapshot of its transaction and
leaves the truncated ranges out of every read. Its other tables stay as the
snapshot holds them. A portal that is opened after the truncate takes the
ordinary read path instead of a direct storage cursor. Evidence:
[`truncate_visibility.rs`](../crates/cassie-e2e/tests/sql_mutations/transactions/truncate_visibility.rs)
and [`row_limited_portal.rs`](../crates/cassie-e2e/tests/pgwire_extended/portals/row_limited_portal.rs).
For [#2333](https://github.com/cntryl/cassie/issues/2333), a transaction can
also rename or alter a table, or its schema, and then truncate it. The recorded
write generation is the committed one under the name that other sessions use, so
the transaction's own changes do not count as a concurrent write. A name that a
table with an index has only inside the transaction, as in a swap of two tables,
does not stop the commit. Evidence:
[`truncate_after_ddl.rs`](../crates/cassie-e2e/tests/sql_mutations/transactions/truncate_after_ddl.rs) and
[`indexed_table_swaps.rs`](../crates/cassie-e2e/tests/sql_mutations/ddl/indexed_table_swaps.rs).

An unchanged foreign key or a recognized sequence default on an existing
table still contributes its target schema to the dependency check. It permits
unrelated table additions when the reference and its existing target definition
stay unchanged. A new reference on either side, a change to a referenced
definition or an unclassified default prevents this shared-schema exception.

A committed row write is not a schema change. It moves the row count and the
maintenance state of its table, and a pending schema change of other tables
publishes over it, in autocommit and in an explicit transaction. This covers
`CREATE TABLE` with `AS` or `LIKE`, `ALTER TABLE`, `ALTER INDEX`, `ALTER SCHEMA`,
`CREATE INDEX`, type and domain changes and the matching `DROP` statements.
Commit still returns `40001` when a table written since the change began:

- is itself created, altered, indexed or dropped by the pending change;
- is the target of a foreign key that the change adds;
- references a key column whose type the change alters;
- is written while the change alters an existing type or domain, or adds a
  materialized view, a rollup or a retention policy.

`TRUNCATE` and the refresh commands replace data that a concurrent write also
maintains, so a transaction that ran one of them keeps the earlier rule.
Evidence:
[`ddl_beside_writes.rs`](../crates/cassie-e2e/tests/sql_mutations/transactions/ddl_beside_writes.rs).

Other overlapping changes, including schema changes, comments and indexes on
existing tables, retain the retryable `40001` behavior. The same applies to
dependent objects, authorization changes and DDL with untracked dependencies.
Writable `REPEATABLE READ` DDL uses the database boundary for definition checks
before binding.
Standalone implicit `CREATE TABLE` without `LIKE` or `AS` stages the owning
database's catalog records so setup avoids copying unrelated table metadata.
Cassie does not replay explicit user transactions. The concurrent
cold/warm, no-op, conflict, cancellation and nested CTAS probes belong to the
coherent bundle's executable gate; executed results are recorded in its PR.
This contract selection alone does not claim container publication.

For [#2011](https://github.com/cntryl/cassie/issues/2011), COMMIT publishes
staged rows only into the table they were staged for. A transaction holds no
table lock. PostgreSQL makes another session's `ALTER TABLE` or `TRUNCATE` wait
for an open writer; in Cassie it succeeds, and the open writer fails. The first
row a transaction stages for a table records the table's identity, its row
layout and the `NOT NULL` and `CHECK` rules the row was checked against. COMMIT
returns `40001` and publishes nothing, in any table, if another session has
since:

- renamed, replaced, dropped or re-created the table;
- added, dropped or renamed a column, or changed a column's type;
- added a `NOT NULL`, `CHECK` or primary key rule;
- truncated the table, in autocommit or in a transaction. A REPEATABLE READ
  transaction counts from its snapshot instead of its first write.

This holds in both isolation levels, for rows written by `INSERT`, `UPDATE`,
`DELETE`, `MERGE` and `COPY`, and with or without a primary key. A retry sees the
new table. Rolling back to a savepoint taken before the first write to a table
removes its record with the rows. The transaction's own schema changes, and
changes of other tables, do not fail the commit. Neither do another session's
new or dropped indexes, defaults, comments and dropped rules on the same table:
COMMIT maintains the indexes, unique keys and foreign keys that exist when it
publishes. A staged row that breaks a new unique index returns `23505`, and one
that breaks a new foreign key returns `23503`.

Claims on rows and unique keys are kept by table name. Until the open writer
ends, another transaction that writes the same key to a table that has taken over
the name waits for it, as it would have waited on the old table.

A pgwire statement outside `BEGIN` is a transaction of its own. Its COMMIT runs
after the statement has released the catalog, so an `ALTER TABLE` that was waiting
can publish first. A single `INSERT`, `UPDATE` or `DELETE` in autocommit can
therefore return `40001` too. PostgreSQL does not do that, so a client that
retries only its explicit transactions must also retry these statements.

An `ALTER TABLE` that runs outside a transaction over REST or in an embedded
process changes storage before the catalog. While it runs, every COMMIT with
staged rows waits, on all tables and in all databases, and so do pgwire autocommit
writes. The wait can last as long as the table takes to rewrite. A COMMIT that
reaches its own timeout first returns `57014` and is rolled back. An `ALTER TABLE`
over pgwire or inside `BEGIN` does not cause this wait. Neither does a rename or a
change of a column type, which run in a transaction of their own on every
interface.

Evidence:
[`open_writer_schema_change.rs`](../crates/cassie-e2e/tests/sql_mutations/transactions/open_writer_schema_change.rs).

## Startup negotiation

Cassie matches PostgreSQL 18.6 before authentication:

- A startup packet without `user` is rejected with FATAL `28000`
  (`no PostgreSQL user name specified in startup packet`).
- With password authentication enabled, a wrong password or an unknown user
  yields the same FATAL `28P01` (`password authentication failed for user
  "<name>"`), so the two cases are indistinguishable. The AWS IAM path is
  unchanged and keeps FATAL `28000` `authentication failed`.
- Protocol 3.0, 3.1 and 3.2 are spoken natively. A startup without `_pq_.`
  options and with a minor up to 2 receives no NegotiateProtocolVersion. A
  minor above 2 receives NegotiateProtocolVersion carrying protocol number
  3.2 (`0x00030002`) and the connection continues as 3.2. Any `_pq_.` option
  is unsupported: NegotiateProtocolVersion lists it with the protocol number
  Cassie will speak (the requested version, capped at 3.2), and the
  connection continues. Any other major version is rejected with FATAL
  `0A000` (`unsupported frontend protocol M.m: server supports 3.0 to 3.2`).
- The negotiated protocol decides the cancel secret in BackendKeyData: 3.0
  and 3.1 sessions receive a 4-byte key, 3.2 sessions a 32-byte key from the
  operating-system CSPRNG (the length PostgreSQL 18 issues). A CancelRequest
  carries `12 + key length` bytes, so its length is 16 up to 268 (keys of 4 to
  256 bytes). It cancels a backend only when the process id and every key byte
  match, including the key length: a 4-byte request never cancels a session
  that holds a 32-byte key, even when it repeats the key's first four bytes.
  Keys are compared in constant time. A CancelRequest of any other length, or
  with a wrong key, is closed silently without a reply.
- GSSENCRequest is answered `N`. At most one SSLRequest and one GSSENCRequest
  are honored before the startup packet; a repeat reaches startup parsing and
  is rejected with FATAL `0A000`.
- `replication` accepts PostgreSQL boolean spellings (`false`, `0`, `off`,
  `no`, unique prefixes). `true`, `1`, `on`, `yes` or `database` is refused
  with FATAL `42501` after authentication succeeds, because Cassie has no
  replication-capable role; any other value is FATAL `22023`.
- A startup packet whose declared length is below 8 closes the connection
  silently.
- After authentication the ParameterStatus set includes `is_superuser`
  (`on` only for `root`), `session_authorization` and `in_hot_standby` (`off`).

## Simple Query transitions

| Start/event | Action and final state |
| --- | --- |
| Idle, eligible success | Begin lazily, execute in order, commit at Query completion, `I`. |
| Implicit origin, eligible failure | Stop at the first error, skip remaining statements, roll back the entire current segment, original error then `I`. |
| Explicit Active, success | Retain staged writes, `T`. |
| Explicit Active, error | Stop immediately, mark failed, `E`. A later textual ROLLBACK in the same frame is not executed. |
| Explicit Failed, non-recovery statement | Reject `25P02` (current transaction is aborted) without mutations, `E`. |
| Whole-frame syntax/resource or unsupported mixed-operation preflight error | Execute no statement from the frame. Roll back an owning implicit segment; fail an existing explicit block. |
| Idle, standalone DDL/catalog | Execute outside transaction staging, existing result then `I`. |
| Explicit origin, DDL/catalog | Reject before mutation; preserve failed-block recovery. |
| Empty Query | Destroy unnamed statement and portal, emit EmptyQueryResponse and one final ready boundary. Finish an owning implicit handoff segment. |
| Table COPY | Complete through its dedicated streaming lifecycle; idle success is `I`, explicit success `T`, explicit failure `E`. |

Every accepted Query has exactly one final ReadyForQuery unless the connection
closes. READ COMMITTED may observe newer committed data between statements;
a suspended portal retains its original snapshot/result and overlay.
The selected shared same-database Data implementation and its pending
qualification are defined in the
[statement Data visibility contract](statement-data-visibility-contract.md).

### ParameterStatus, notices and zero-column results

ParameterStatus is sent once, immediately before ReadyForQuery (after the last
statement or the error for a Simple Query; at Sync for an extended cycle), and
only for reportable parameters whose value differs from the last reported
value. Values that were rolled back or are transient are not reported: a `SET`
in a batch that then fails, or a `SET LOCAL` reverted at commit.

Simple Query emits these NoticeResponses before the statement completes:

| Statement | Notice |
| --- | --- |
| Standalone `SET LOCAL` outside a transaction block | WARNING `25P01` `SET LOCAL can only be used in transaction blocks`. None inside a multi-statement Query, as in PostgreSQL. |
| Idle `ROLLBACK`/`ABORT` | WARNING `25P01` `there is no transaction in progress`; the command tag is unchanged. |
| `CREATE TABLE`/`INDEX`/`SEQUENCE IF NOT EXISTS` on an existing object | NOTICE `42P07` `relation "x" already exists, skipping`. |
| `CREATE SCHEMA IF NOT EXISTS` on an existing schema | NOTICE `42P06` `schema "x" already exists, skipping`. |

A SELECT with no output columns (`SELECT FROM t`, bare `SELECT`) returns a
RowDescription with 0 fields and DataRows with 0 columns, in Simple Query and
in extended Describe/Execute.

## Controls inside a cycle

| Origin/control | Transition |
| --- | --- |
| Idle, BEGIN | Start explicit READ COMMITTED transaction, `T`. |
| Implicit, BEGIN | Promote the same stage to explicit: retain writes, conflict intents and original rollback snapshot, `T`. |
| Explicit Active, BEGIN | Keep the transaction and, for a Simple Query, warn with `25001`, as PostgreSQL does (#2586); `T`. Characteristics that no longer can change give `25001`, `E`. |
| Active implicit, COMMIT/ROLLBACK | Finish current segment and clear its portals. Later eligible statements start a new implicit segment. |
| Explicit Active, COMMIT/ROLLBACK | Finish the block and clear its portals. Later eligible work may start a new implicit segment. |
| Explicit Failed, ROLLBACK | Discard writes, restore session snapshot, release owned resources, `I`. |
| Explicit Failed, supported ROLLBACK TO | Preserve existing savepoint recovery, `T`. |
| Explicit Failed, COMMIT | Roll back the failed block as PostgreSQL does: no error, command tag `ROLLBACK`, `I`. |
| Idle, COMMIT/END | Preserve rejection `22000`, `I`. |
| Idle, ROLLBACK/ABORT | Preserve idempotent rollback and command tag, emit WARNING `25P01` (`there is no transaction in progress`), `I`. |
| Idle, SAVEPOINT/RELEASE/ROLLBACK TO | Reject `25P01` (can only be used in transaction blocks), `I`. |
| Implicit, SAVEPOINT/RELEASE/ROLLBACK TO | Reject `25P01` and roll back the implicit segment. |
| Explicit Active or Failed, RELEASE/ROLLBACK TO missing savepoint | Reject `3B001`; the block is or remains failed, `E`. |
| Explicit Active, supported savepoint action | Preserve existing semantics and explicit ownership. |

`BEGIN; INSERT 1; COMMIT; INSERT 2; SELECT 1/0` therefore retains 1 and
rolls back 2. `INSERT 1; BEGIN` retains 1 privately until explicit completion.

## Extended transitions and joined handoff

| Event | Transition |
| --- | --- |
| First eligible Execute | Begin implicit extended ownership unless explicit ownership already exists. |
| Further Execute, resume or Flush | Retain the current stage; emit ordinary results without intermediate commit or ReadyForQuery. |
| Successful implicit Sync | Commit and release segment portals, cursors, reservations and cancellation ownership; one `I`. |
| Explicit Sync | Preserve active/failed block; one `T`/`E`. |
| Extended error | Roll back implicit work promptly or mark explicit block failed; emit error and discard dependent messages until Sync. |
| Recovery marker, Query/Execute/Parse/Bind/Describe/Close | Discard effects until Sync. Flush may flush output but cannot execute or commit. |
| Recovery Sync | Clear recovery marker and segment resources; one `I` or `E`. |
| Standalone DDL as first Execute | Execute immediately and close its execution portal; mark Standalone Complete. |
| Further Execute after standalone DDL before Sync | Reject `0A000`, enter recovery; earlier completed DDL remains visible. |
| DDL inside an implicit origin, or unselected DDL inside an explicit origin | Reject before mutation and fail the owning origin. |
| Extended COPY/image operation | Preserve unsupported `0A000` and origin-aware Sync recovery. |
| Terminate/disconnect | Roll back uncommitted work and release execution/resource ownership; no ready response required. |

A healthy unfinished extended segment and an incoming eligible Simple Query
**join atomically**. The Query sees the prefix's staged writes. On success both
prefix and suffix commit before its final `I`; on error both roll back and later
statements are skipped. A subsequent Query can execute before Sync; that later
Sync publishes nothing from the completed handoff. Query BEGIN promotes the
same transaction, including its original rollback snapshot, and returns `T`.
Query COMMIT/ROLLBACK completes the owning segment using the control table.
Unsupported mixed operations are rejected before execution and roll back an
owning implicit segment. An already failed extended cycle continues discarding
Query until Sync; healthy handoff does not bypass that gate.

The streamed standalone DDL exception is deliberate: a later disallowed Execute
cannot retroactively undo DDL whose CommandComplete was already sent.

Parse/Bind/Describe failures and completely framed decoder errors use the same
owning-origin failure law as execution errors. A completed or suspended portal
cannot bypass the shared failed-transaction recovery check when Execute is
retried after recovery Sync. Only the existing ROLLBACK/ROLLBACK TO recovery
statements can execute inside a failed block.

## Object and resource ownership

Named prepared statements belong to the connection and survive transaction
completion until Close or replacement. Every accepted Simple Query destroys the
unnamed statement and unnamed portal, including empty/error Query. Destroying
a statement closes all portals referencing it, including named portals.
An accepted Simple Query ending idle also completes any preceding preparation-only
extended segment and closes its portals, including empty Query and whole-frame
syntax/resource rejection. It does not destroy named prepared statements.

Portals belong to their explicit transaction or implicit/preparation segment.
Close them at owner commit/rollback, preparation-only idle Sync, statement-close
cascade, or disconnect. Suspended portals may resume within that owner. Clients
paging across Sync must use explicit BEGIN; preserve the original snapshot and
cumulative resource limits. Explicit Sync retains live transaction portals.

### Local paged ORDER BY spill

Persisted local instances can opt in to ordered scratch with the three
[`CASSIE_PGWIRE_SORT_SPILL_*` settings](environment-variables.md).
A simple query, an unnamed unlimited Execute, or a named positively paged
Execute can spill a direct integer and text projection from a single RowStore
scan ordered by both projected columns in either order. The input, keys
or sort workspace may reach the local query budget. The retry requires a
matching local memory refusal, a pinned source and no staged changes. It
builds ordered runs a row at a time and sends the result in bounded pages.
The direction and NULL placement of each key are independent. Index order,
limited queries and other shapes keep their normal paths.

A named portal can also use the path on its first positively paged Execute inside
an explicit READ COMMITTED transaction. The supported query uses a single
RowStore collection scan, projects a direct non-null BIGINT and a direct
non-null TEXT field, and orders by a different direct nullable BIGINT field.
The original plan and statement snapshot determine the source, output
descriptor, null placement, direction, and tie order. Bind-held views and
transaction overlays use their existing execution paths.

Cassie runs the ordinary fitting sort first. For the single-key shape, only a
refusal from the request's local sort workspace can open native scratch.
Fitting queries keep their
existing single source pass when scratch capacity is full. An admitted retry
rereads the pinned source and stages the entire result before it sends the
first row. The usual result row limit applies. A valid suspended portal keeps
the same forward reader for later Execute messages. An exact positive fill
still suspends, and the next admitted Execute reports the remaining rows or
`SELECT 0`.

Each connection can own one native spill through file retirement, and the
runtime limits concurrent owners across all connections. Spill reservation
refusals use `54000`. Request cancellation uses `57014`. Close, transaction
retirement, and transport shutdown release the native owner through blocking
cleanup. An active Execute accounts for the native memory along with its
decoded and encoded page. The retained connection and active request share
one backing charge when their budgets share a pool.

The local scratch test fixture counts completed reads and writes of native run
files, including merge work. These totals cover the actual file handles and
exclude WAL and catalog traffic. They measure cumulative I/O separately from
live run bytes. The counts are test observations, with no production metric.

The selected owner repair for #1290 stamps wire portals with their transaction
UUID and generation, or the captured idle preparation segment. Bind publication
validates its captured UUID, generation and rollback epoch under the transaction
mutex before replacing any portal or publishing its read view. A changed or busy
owner returns `25000` without `BindComplete`. This check does not wait on the
async connection thread. Additional owner metadata and its retained names use the
connection's portal memory tracker and are released on close, cascade and disconnect; the additional
retained ownership can reject a tight budget with `54000`.

Only that operation's recorded idle-to-active BEGIN may adopt idle preparation portals
into its new transaction. A generation change alone never grants adoption.
Retirement removes only the matching owner's portals, preserving a replacement
transaction's portals and named prepared statements. Portal lifetime comparisons
ignore rollback epoch: `ROLLBACK TO` does not end the owning transaction, while
publication still validates the captured epoch. SQL `DECLARE ... WITH HOLD`
cursors use a separate session namespace and retain their existing semantics.
These repairs and their focused controls passed in the default suite at
`843500f8`. The [qualification record](evidence/runtime-closeout-2026-11-17/README.md) preserves later
mechanical/name-only changes, affected checks and publication-head hosted
qualification separately.

Cancellation, deadlines, serialization/output-shape failures and resource errors
follow the same origin-specific failure rules. Release rows, cursor/snapshot,
reservations, cancellation registration and worker ownership promptly; stale
resumes must not rerun mutations. Preserve bounded explicit recovery state.

## Finite acceptance and remaining qualification

The focused runtime owners are
[transaction boundaries](../tests/pgwire_extended/transactions/transaction_boundaries.rs) and
[portal handoffs](../tests/pgwire_extended/transactions/transaction_portal_handoffs.rs), using
[independent raw-wire sessions](../tests/support/pgwire_transaction_boundary.rs).
Prefix CommandComplete is the observer barrier; five-second reads bound every
ready boundary. Each case asserts I/T/E, concrete frame sequences or payloads,
and committed state rather than treating an error response as rollback proof.

| #755 owner | Implemented finite disposition and executed case |
| --- | --- |
| WIRE-009 | Ordered results and stop at first error: `should_roll_back_an_idle_simple_query_batch_on_error` asserts the earlier prefix is absent and later mutation skipped; whole-frame parsing and mixed-DDL rejection execute no frame prefix. |
| WIRE-010 | Implicit Query/Sync ownership: `should_keep_extended_writes_private_until_sync`, joined success/failure, later Sync/no-republication and `should_finish_unsynced_implicit_work_on_simple_commit_or_rollback`. Same-stage BEGIN retains writes and its original session rollback snapshot; explicit COMMIT can end one segment before a later failed implicit segment. |
| WIRE-015 | Direct unnamed statement Describe and unnamed portal Execute after accepted Query; named prepared statements survive, portals derived from destroyed statements close. Empty/error Query and preparation-only normal/recovery Sync close idle segment portals. |
| WIRE-022 | `should_discard_simple_query_messages_after_failed_extended_work_until_sync` proves skipped mutations, one recovery ready and a healthy sentinel. Original parse-error pipelining owners remain preservation controls. |
| WIRE-024 | Explicit failed E persists through Sync until ROLLBACK; implicit commit failure returns its original 23503 and I at the same Sync. Read committed succeeds; repeatable read/serializable and nested explicit BEGIN remain rejected. Output-limit failure produces E in an explicit block; revoked COPY access rolls back implicit ownership to I. |

Standalone extended DDL first/second Execute, mixed Simple DDL, explicit table
COPY commit/rollback and implicit COPY rejection have separate named cases.
Disconnect acceptance observes zero sessions, prepared statements, portals,
accounted query memory and operator workers before querying committed state
from a new independent connection. Existing snapshot, retained-memory, result-cap,
completion/non-reexecution and cancellation owners in `tests/pgwire_extended.rs`
now explicitly BEGIN when retaining a portal across Sync.

The completing PR retains genuine red/green transcripts and exact validation
commands; passing these cases does not prove every protocol interleaving.
Broader snapshot/resource qualification remains [#757](https://github.com/cntryl/cassie/issues/757),
transaction publication/visibility qualification [#763](https://github.com/cntryl/cassie/issues/763),
and packet/client workflow qualification [#780](https://github.com/cntryl/cassie/issues/780).
No stronger isolation, distributed transaction or general PostgreSQL
server-parity claim follows from this finite acceptance.


## Selected v0.2 snapshot profile (2026-11-04)

The user approved this contract direction on 2026-11-04. It is delivered and
qualified for v0.2.0 as recorded in the
[v0.2.0 qualification record](#v020-repeatable-read-qualification-record-2026-11-12).
The full locked suite passed on PR #1242 (commit `d2486540a`, 12,022 passed),
so the regressions the sections below describe as authored or unexecuted have
executed and passed. Unselected forms keep their deterministic rejections.

### #819

Keep READ COMMITTED as default. Add REPEATABLE READ for read-only and read-write
transactions within one database family. Acquire a retained data/catalog view on the
first snapshot-taking statement, overlay own writes, and retain it through transaction
completion and suspended portals. Savepoint rollback restores own writes/catalog changes
without advancing the snapshot. Use first-committer-wins write validation: a write based
on a row changed since the retained snapshot fails with 40001 before publication. Reject
SERIALIZABLE and DEFERRABLE in the new RR profile with 0A000. Preserve the existing
READ UNCOMMITTED-to-READ COMMITTED alias and its fresh command snapshots; adding RR
does not remove that supported behavior. Do not claim predicate-serializable guarantees. Finish owner-wait/error-phase semantics
for the selected scalar primary/unique shapes across supported INSERT/UPDATE/ON
CONFLICT/COPY paths before claiming unrestricted projector concurrency.

Use direct existing Midge statement/snapshot primitives plus a transaction-owned
retained view; no durable snapshot image or new Midge API is assumed. Prove Midge can
retain the required view before runtime work; if not, record the upstream dependency.
Bound retained resources/wait graph, release on commit/rollback/disconnect/cancel,
report 40P01 for detected wait cycles and 57014 for cancellation. Existing transaction
error and ReadyForQuery carriers remain authoritative. No persistent format change is
needed for isolation itself.

### v0.2.0 REPEATABLE READ qualification record (2026-11-12)

Selected REPEATABLE READ (read-only and read-write, one database family) is
supported for v0.2.0. Executed evidence:

| Obligation | Evidence |
| --- | --- |
| Retained view from the first snapshot statement; own-write and own-DDL overlay; savepoint recovery | [`repeatable_read.rs`](../tests/sql_mutations/transactions/repeatable_read.rs), [`repeatable_catalog.rs`](../tests/sql_mutations/transactions/repeatable_catalog.rs), [`repeatable_own_views.rs`](../tests/pgwire_extended/transactions/repeatable_own_views.rs), [`repeatable_read.rs`](../tests/pgwire_extended/transactions/repeatable_read.rs) |
| First-committer-wins: a write to a row changed or deleted after the view fails with `40001` before publication; disjoint rows commit | [`repeatable_bounds.rs`](../tests/sql_mutations/transactions/repeatable_bounds.rs) (`should_reject_repeatable_update_of_a_row_changed_after_the_retained_view`, `should_reject_repeatable_delete_of_a_row_changed_after_the_retained_view`, `should_reject_repeatable_update_of_a_row_deleted_after_the_retained_view`, `should_reject_repeatable_delete_of_a_row_deleted_after_the_retained_view`, `should_allow_repeatable_delete_of_an_unchanged_row`); INSERT conflict targets in [`repeatable_conflicts.rs`](../tests/sql_mutations/transactions/repeatable_conflicts.rs) |
| Resource bound: retained history is limited by `CASSIE_REPEATABLE_READ_HISTORY_MEMORY_BUDGET_BYTES`; a commit whose keys do not fit is remembered by the tables it changed, so it still publishes, and an older REPEATABLE READ transaction that writes such a table may fail with `40001` although its own rows are unchanged | `should_write_more_rows_than_the_history_budget_holds`, `should_fail_an_older_writer_of_a_table_whose_changes_did_not_fit_the_history`, and the `row_history` unit tests, which check one byte below and at the boundary |
| Cancellation returns `57014`; a savepoint keeps the original retained view; full rollback releases it | [`repeatable_cancellation.rs`](../tests/pgwire_extended/transactions/repeatable_cancellation.rs) |
| Wait-cycle detection: RR unique-key owner waits share the READ COMMITTED wait registry and report `40P01` | [`repeatable_waits.rs`](../tests/sql_mutations/transactions/repeatable_waits.rs) |
| `SERIALIZABLE` and RR `DEFERRABLE` return `0A000`; `SET TRANSACTION ISOLATION LEVEL REPEATABLE READ` only before the first snapshot or savepoint | [`transaction_isolation.rs`](../tests/sql_mutations/transactions/transaction_isolation.rs) |

An `UPDATE` or `DELETE` whose matched row was removed by a competing commit
after the retained view used to fail with a generic execution error. It now
returns `40001` (serialization failure) under a REPEATABLE READ owner.

Outside v0.2.0 and not delivered:

- The 2026-10-29 broader owner-wait paths (`UPDATE`, `MERGE`, `COPY`, composite
  and expression unique keys) are not part of this release. Operators must
  serialize all writers to each affected table from transaction start through
  commit or rollback when a conflict is outside the documented single-column
  `INSERT`/bounded `ON CONFLICT` wait slice, and must treat statement success
  and `RETURNING` values as provisional until commit.
- PostgreSQL 18.6 stale-base ALTER-after-snapshot parity (ALTER of a table that
  was created outside the snapshot, with tuple-mask visibility of added columns,
  defaults and indexes) is not delivered. Cassie preflights the selected
  catalog baseline on every RR catalog write and returns `40001` when it has
  changed; that deliberate guard is the supported behavior and is not parity.
- Predicate-serializable guarantees, `SERIALIZABLE`, and cross-database
  transactions.

### Explicit nullable columns

`CREATE TABLE` and `ALTER TABLE ADD COLUMN` accept explicit `NULL` column syntax,
including repeated or named NULL clauses. The clause is equivalent to omitted
nullability; it creates no persistent constraint identity. Conflicting NULL and
NOT NULL, inline PRIMARY KEY, SERIAL or IDENTITY declarations return SQLSTATE
`42601` before publication. A table-level primary key may supply NOT NULL after
an explicit nullable column, matching PostgreSQL. A later ALTER may also add
NOT NULL to the originally nullable column.

### RR snapshot acquisition and catalog authority

Pinned PostgreSQL 18.6 probes on 2026-11-04 distinguish transaction ownership
from snapshot acquisition. Inside an already-explicit RR block, a qualifying
Parse or Bind may acquire the first snapshot before Execute. Executing constant
`SELECT 1` also acquires it. SHOW, SAVEPOINT and Describe alone do not acquire
the data view. Idle and READ COMMITTED preparation-only mutation ownership stays
unchanged. The selected implementation follows these observed boundaries.

SQL catalog object rows use the retained metadata view. Ordinary descriptor/name
lookup and authorization remain current: the native oracle excludes a newly
created table from `information_schema.tables` in the older RR snapshot, yet a
direct SELECT from that table resolves and returns its snapshot-visible empty
result. Existing dynamic settings and session-object catalog branches remain live.

The selected owner is a transaction-retained Arc over the existing published
Midge statement-read owner and a separately admitted controlled Catalog snapshot.
Its lifetime is independent of the first Parse/Execute request guard and of
savepoint rollback. Query/portal owners may share it; the last transaction/portal
owner releases its charge. Explicit-error recovery retains only the bounded
transaction snapshot needed to keep ROLLBACK TO on the same view; statement
resources still retire on error/cancellation.

Jev selected the observed explicit-RR acquisition classification (0.93), separate
SQL catalog/current descriptor authorities (0.96), and transaction Arc ownership
(1.00). The controlled detached Catalog approach was selected at 0.97 after
reviewing its 22 typed maps and current cache-backed hydration callers. The 0.86
uncharged-clone and 0.94 JSON-length-only accounting leads require typed admission
and ownership probes before qualification. These are advisory decision records;
the source, pinned oracle and executable tests establish acceptance.

The first runtime increment may qualify read-only RR independently. Read-write
RR remains rejected until per-row first-committer-wins validation, disjoint writers,
ABA behavior and the selected owner-wait/error phases pass on published Midge
0.5.1. No Midge engine/source/registry/dependency change is selected.

Snapshot acquisition uses PostgreSQL 18.6's phase distinction. Execution defaults
utility statements to snapshot-taking except transaction controls, SET, SHOW,
and FETCH/MOVE among Cassie's supported statements. Parse uses the upstream
analysis classes (queries/DML, EXPLAIN, DECLARE, CALL, and CREATE TABLE AS); Bind
uses those classes or parameter input. Describe does not acquire a view. Pinned
wire probes confirm constant SELECT, Parse, Bind, PREPARE, DECLARE, EXPLAIN,
CALL, and DEALLOCATE capture before a competing commit; SHOW/SAVEPOINT and
Describe do not. Jev selected this phase-aware classification (0.93) and blocking,
cancellable Parse admission (0.90); these are advisory choices backed by the
upstream functions and executable probes, not support proof by themselves.

Read-write integration is still an explicit gap, not an upstream capability
absence. Published Midge 0.5.1 retained assertions can detect ABA and allow
disjoint rows, as the adapter capability probes demonstrate. The proposed pair
of retained read/write transactions cannot be assumed to share one snapshot:
current collection gates do not cover the public native `database_tx` and raw
write paths. Further, replaying writes against the older transaction without
fresh metadata handling can overwrite a newer shared data epoch, index state,
or collection generation. A whole-database epoch assertion would reject valid
disjoint writers and is not the selected contract. Jev selected retaining the
read-only boundary while recording this integration gap (0.99), with a material
candidate gap of 0.84. Authored native probes cover separately captured views
and rejection of newer expected values against older assertion snapshots; their
execution is deferred to the frozen bundle gate. A future Cassie-only design
may investigate a single retained RW read owner, fresh operation preparation
and replay, portal retirement, and complete publication/epoch synchronization.
It must be proved before read-write RR is enabled; Midge changes remain excluded.

Runtime scalar access paths also respect the retained view. A current index
descriptor can refer to a prefix created after the data snapshot, so scalar
selection, bounded indexed joins, and full-text scalar prefilters must decline
that index and use their existing row or exact fallback. Eligibility compares
borrowed read definitions and the current/retained nonzero collection identity.
When current index IDs are present they must match the retained IDs; logical
SQL catalog entries can omit them, in which case the existing native resolver
loads both from retained Data metadata. Identical names/definitions are not
sufficient for a newly recreated table with a different collection identity.
This does not replace current binding or shared plan-cache inputs. Jev selected this narrow eligibility contract at 0.99. The 0.60 identity
lead is covered by authored unchanged/replaced/renamed, REINDEX, and drop/recreate
controls, pending the frozen executable gate. Existing column-batch,
time-series, full-text artifact, and ANN readers have separate missing-artifact
or snapshot-generation fallback checks; their source inventory is retained in
the validation record.

Encoding descriptor authority is captured in the read owner. Ordinary READ
COMMITTED statement owners preserve their existing frozen Data metadata law;
RR owners use current encoding descriptors with historical rows. The immutable
owner distinction survives worker/cursor sharing. Jev selected it at 0.99 after
identifying the unconditional-fresh descriptor regression at 0.88; authored RC/RR
controls and current rename/add-column reads await the frozen executable gate.



### Next read-write design gate

The next selected investigation is a Cassie-side publication gate per database
family. Every publishing `AdapterTransaction::commit` must participate, including
SQL/REST document mutations, graph/time-series/fresh loads, DDL backfills and
maintenance sidecars. Pure overlay staging does not publish. Capture the retained
RW assertion fence and readonly data view while that same gate is held, under
the catalog publication boundary. Existing per-collection and referential gates
remain necessary for preparation and constraint ownership. The read-only
baseline had no general database publication gate; the common Cassie-only guard
is now authored as a prerequisite, pending the coherent RW executable gate.

Jev selected investigating assertion-only old-start row validation followed by
existing fresh atomic document publication while the complete gate remains held
(0.99), rather than adding a controlled operation recorder/replay path. Published
Midge 0.5.1 explicitly validates assertion-only commits server-side. The first
native commit writes no SQL data; the second reuses fresh uniqueness, index,
generation and data-epoch preparation. A competing protected writer must not
publish between them. This is a design selection, not an implemented guarantee:
the separate conditional race/atomicity lead remains 0.74 and requires both
native assertion-only ABA/disjoint probes and synchronized competing-writer
coverage of the complete publication window. No whole-database epoch assertion
is selected.

Both commit strategies consume the retained native fence. The selected lifetime
for a failure during a new RW RR COMMIT attempt is to retire the entire block and
its owners to Idle, matching PostgreSQL 18.6 `AbortCurrentTransaction`'s
`TBLOCK_END` branch (Jev 0.88). Errors in earlier ordinary statements still retain
the bounded snapshot/fence for savepoint recovery. Existing READ COMMITTED
behavior is not changed by this investigation.

The supported SQL/projector/document mutation APIs and public raw point writes
must all be covered by the private observed adapter path. A returned native
read-write transaction cannot be observed at its later commit. The selected
interop boundary is therefore mutually exclusive for each Midge instance: once
any public native writable transaction has been returned, new read-write RR
capture fails with `0A000` until that instance is closed; once tracked read-write
RR has been admitted, subsequent public native writable transaction factories
fail with `0A000` for the rest of that instance's lifetime. One private admission
lock protects both transitions. No public reset knob is added. Read-only RR,
READ COMMITTED, read-only native transactions and ordinary private SQL/REST
writers remain available, subject to normal recovery admission. Jev selected
this source-compatible fail-closed policy at 0.71.

Empty-only `DROP DATABASE` also uses the native admission lock. Its
restriction applies to the destination physical family. An issued raw writer
cannot be observed through its final outcome, so a drop of that family is
refused until a new storage instance recovers after the old handles close.
Once retirement is admitted, a new raw writer for that family is rejected.

For a logically empty database with deferred schema cleanup in the target
physical family, `DROP DATABASE` returns `55P03` (`lock_not_available`). The
database stays registered while cleanup is pending. Statement completion can
reclaim the artifacts after older readers release their schema epochs, and a
subsequent `DROP DATABASE` can retire the database after checking physical
emptiness. See [database lifetime](database-families.md).

The exact public native factories are `schema_tx`, `data_tx`, `database_tx`,
`temp_tx`, `default_tx` and `begin_families_tx`. `Midge.engine` is private to the
adapter; Midge exposes no native Engine Arc/reference or dereference. Public
`database_family`, `storage_layout`, `bootstrap_families` and
`ensure_families_ready` return native column-family handles whose published
0.5.1 API is only `new`, `id` and `name`; they cannot create a writer. A native
read-only transaction rejects `put`, `insert`, `delete` and `delete_range`, and
has no mode-changing API. The internal AdapterTransaction mutable dereference
must be removed so every authoritative mutation uses an explicit observed
wrapper. Internal initialization, SQL/REST, cache and cleanup writers use private
factories and must not latch native-escape mode. New native handle APIs require
the same capability audit before they can participate in this profile.

Common obligations remain: per-command own-write overlays over one retained
committed view, own catalog changes over the original catalog snapshot, precise
unique/ON CONFLICT owner waits and invisible-target errors, bounded resources,
legacy and column-store row identities, and complete savepoint/portal/error
lifetimes. In particular, current RC conflict-intent resolution must not silently
retarget an RR upsert to a row absent from its snapshot. RW remains rejected
until the selected obligations and frozen executable gate pass.

The publication gate must survive an unknown native commit outcome. Midge 0.5.1
states that an admitted timed-out write may still apply after the caller returns;
a mutex released at that return alone cannot fence later publication. The
selected Cassie guard therefore latches an instance-wide recovery-required flag
before releasing the gate after any native `OutcomeUnknown`. New publishing
operations and new RR snapshot acquisition reject until that Midge instance is
closed and a new instance completes normal recovery. Existing retained reads and
transaction cleanup may still retire their owners. A weak gate cache must not
clear the recovery-required state. Known-not-applied conflicts or stalls do not
set it.

The blocked operation uses a private adapter error mapped to existing terminal
storage SQLSTATE `58030`; its message states that an earlier write is unconfirmed,
that the new commit was not submitted, and that recovery/reconciliation is
required. It is not reported as a new unknown-outcome write or a retryable stall.
Jev selected the instance lifetime and this diagnostic contract at 1.00 each. The
remaining conditional race lead is 0.30 and requires synchronized late-outcome,
blocked-capture/blocked-publication, known-not-applied, gate-owner retirement and
recovered-instance controls before the guard can qualify RW.

Publication waits use the current blocking request's private control scope
(Jev 0.97), with interruption checks while waiting and immediately before native
submission. A retained RW fence does not retain the cancellation token from its
initial Parse or Execute. Nested SQL/document calls inherit the originating
request; standalone administrative document/COPY calls establish their current
cancellation/deadline owner. The scope never crosses an async suspension.

The publisher inventory also includes database lifecycle journal transactions,
unpublished database import transactions, bootstrap layout writes, Temp cleanup
and vector staging cleanup. Their internal native transactions participate in
the same private adapter outcome/gate handling. Native column-family create/drop
outcomes latch recovery-required state too; an unknown create outcome must not
be converted to success by an existing-family lookup fallback.

Quarantine also blocks new reads and metadata admission. New ordinary SQL
Parse/Describe/Bind/Execute, cached results, suspended portal resumes, SQL cursor
FETCH, and ordinary REST routes reject with terminal `58030`/HTTP 503. Fresh
private adapter read acquisition rejects too. A request accepted before the
latch may finish only from its already pinned immutable data and owned encoding
descriptors/results; a fresh descriptor/read acquisition can fail it. No new
Execute is permitted merely because a portal retains a cursor or buffered rows.
Any unknown-outcome diagnostic returned to the caller retains its original
write outcome. Existing best-effort Temp cache cleanup may still ignore its
error for an already accepted read, while the instance remains quarantined;
subsequent fresh reads and publications reject. This preserves the selected
owned-response completion boundary without exempting cache commits from latching
(Jev 0.77).

Plain full ROLLBACK/ABORT remains local cleanup after quarantine; once classified,
it retires transaction owners before response allocation. COMMIT or a chained
transaction-end attempt retires the block to Idle and reports the terminal
unsubmitted-operation error; it cannot publish or start a replacement block.
Terminate, EOF and protocol synchronization remain available for cleanup.
Healthy transaction behavior is unchanged. Jev selected these SQL cleanup and
in-flight boundaries at 1.00 each.

The REST exception is an explicit GET-only public health/liveness allowlist:
`/health`, `/healthz`, `/readyz`, `/startupz`, `/liveness`, `/livez`, and `/targetz`.
Post-quarantine readiness uses only in-memory/cached observations and is false;
process liveness may remain true. `/metrics`, authentication, administrative,
static/UI and ordinary data routes are not exceptions: existing stored-token
authentication and capacity reads cannot be assumed safe after uncertain
metadata publication. Admission must run before auth storage access and again
when a worker begins after body awaits. Jev selected this finite allowlist at
0.97. Closing/reopening the storage owner through normal recovery is required;
no public reset endpoint or flag-clear operation is added.

The common implementation keeps SQL controls and the originating REST worker's
absolute deadline/cancellation in one fixed, stack-scoped pair. Nested SQL or
document helpers cannot replace the REST deadline with a later SQL deadline.
Blocked publication and snapshot-window acquisition check both authorities
before waiting, while contended, and immediately after acquiring the gate. No
first-Parse/first-Execute cancellation owner is retained in the publication gate.



### Read-write command overlay ownership

The private read owner separates one immutable committed-data core from each
command's COW own-write overlay (Jev 0.97). The core retains the same published
native transaction, engine, family identity, epoch and descriptor authority. Each
new wrapper and overlay has its own admission; shared backing remains charged
until its last owner. Read-only RR continues to reuse its whole initial owner
without charging a second request. A RW command shares the committed core and
captures the current own-write map while the session transaction lock is held.
Savepoint restoration changes future command maps while existing portals retain
their original command map. RW mode remains disabled until its commit fence and
remaining acceptance obligations are complete.

A modifying CTE's atomic working session has a different identity from its
originating session. Its SQL source reads must retain the original command's
COW map rather than recapturing earlier sibling CTE effects. A private rebind
requires the owner to match the original session and Midge/database, then
rebinds only that admitted immutable map to the working identity. The rebound
controls flow through the existing query-read boundaries for ordinary atomic
DML and the simple upsert wait path. Constraint and mutation validation retains
its live own-write behavior; a global rebound thread-local scope would wrongly
hide a parent inserted earlier in the same command from a foreign-key check.
Jev selected these existing read boundaries at 1.00 after source inspection;
no global session-identity check is weakened.



### Selected row-fence integration

The new RW owner retains a separately admitted private boxed read-write native
transaction, using its old start sequence and `LastWriteWins` only for the
assertion-only validation step. It is captured with the immutable Data view
under the same Cassie database publication gate. The fence owns its engine Arc
and narrow memory lease; it retains no request cancellation/deadline token.

For each final changed row, validate the modern row key, the column-store row
marker, and the legacy document key against that retained native start. The
current/own-DDL catalog supplies the relation identity without cloning a large
encoding descriptor. If any representation existed in the retained view, all
three are asserted, including the other absent slots; a marker rewritten with
the same value still conflicts through the published start-sequence check. If
all three were absent, compare those keys with a fresh same-family read under
the complete publication window. Any current representation rejects with
`40001`; if all remain absent, allow the new row. Normal document publication
is an upsert, so uniqueness alone cannot protect a newly staged row from a
later direct document writer using the same physical row identity. This bounded
mixed-interface overlap fails before user publication (Jev selection1.00,
error identity0.98), without claiming PostgreSQL RETURNING/wait phase for a
direct document API. PostgreSQL 18.6 permits a new insertion after another transaction's
completed insert/delete against an originally empty view; an old missing-key
assertion would incorrectly reject that case. The six pinned PK/UNIQUE controls
supersede the earlier blanket-absence design judgment; Jev selected this
correction at 1.00. Do not assert the shared data epoch or unrelated rows.

Cassie admits its boxed owner and constructed key/value input buffers against
the current commit request; the native assertion pool remains independently
bounded by Midge (selected at 1.00). Borrow final staged identifiers rather than
cloning their JSON payloads. Acquire existing referential/collection gates before
the database publication window, then keep that window through assertion-only
validation and fresh normal atomic publication. Every new RW COMMIT attempt
failure retires the block to Idle and returns its original error; earlier
statement errors keep the snapshot/fence for savepoint recovery (selected at
1.00). This is an implementation contract; RW support remains unselected at
runtime until the complete accepted behavior and executable gate pass.


### Selected early conflict authority

Pinned PostgreSQL 18.6 rejects an actual current PK/UNIQUE conflict target
changed after the retained view with `40001` at INSERT, before RETURNING or
DO UPDATE filter evaluation. The 24-case oracle includes same-payload UPDATE,
changed UPDATE, delete/reinsert, target absent from the older view, DO NOTHING
and DO UPDATE WHERE FALSE. A final changed-row fence alone cannot cover these
no-write actions or the required error phase. The six current-empty controls
allow a new INSERT after another transaction's completed insert/delete, so the
check applies to the resolved current target, not every formerly absent key.

The selected Cassie-only supplement is bounded process-local authoritative-key
mutation history (Jev 0.93), with no persisted format or Midge change. Under the
complete database publication gate, a RW snapshot registers the current checked
local publication sequence. Every private adapter point put/delete records
modern row, column-store row-marker and legacy document keys even before any RR
owner exists, because a writer can stage before capture and commit afterwards.
Same-value puts count as mutations. Deferred overlays publish no history until
the actual native transaction publishes them.

Before native publication, admit all history growth. Install confirmed mutation
sequences infallibly after native success and before releasing the same gate;
known failures install nothing, and unknown outcomes quarantine the instance.
A resolved conflict target whose key changed after the retained sequence fails
before either conflict action/filter/RETURNING, with an exemption for the
transaction's own staged row. Keep the old-present native final written-row
fence as a separate first-committer-wins authority. RR conflict-intent resolution
must not take READ COMMITTED's fresh-target retry path.

A dedicated bounded budget per physical database family, configured with
`CASSIE_REPEATABLE_READ_HISTORY_MEMORY_BUDGET_BYTES` (default 10 MiB), owns
stage-key logs, history keys,
container backing, active registrations and publication preparation overlap
(Jev 0.86). It retains no request cancellation/deadline. Exhaustion never
refuses a write (amended, Jev 1.00): the commit is remembered by the tables it
changed instead of its keys. An older RR transaction then fails with `40001`
when it updates an existing row of such a table through `ON CONFLICT`, or writes
more rows than the native check holds. That may be a false conflict but never
misses one. Registering an RR writer still returns `54000` when its own registration
does not fit. Sequence exhaustion fails before publication. Registration/drop and pruning use the
same family owner and lock ordering; release history after the last relevant
snapshot. New physical families/restores establish a new baseline, while renames
preserve stable modern relation identity and log any legacy-key rewrites.

This amendment selects implementation work, not support qualification. RW stays
rejected until early-phase/ABA/no-write, disjoint writer, native-interop,
resource, savepoint/portal and recovery obligations pass the frozen full gate.



The private history uses sorted capacity-coupled vectors (Jev 0.99), with
pre-admitted replacement overlap through the existing retained-memory helper.
Only keys absent from the current history require new history slots; rewriting
an existing key must reuse its slot. Stage-key ownership moves into confirmed
history without copying after native success. The independent tracker itself is
created lazily, only after the complete header allowance is checked. The private
mutation error carrier preserves native failures and maps new accounting
failures to the existing typed resource error (`54000`); Jev selected this
caller-preserving refinement at 0.99 after the exact conversion/lint inventory.
Authored confirmation-time budget-exhaustion and full-directory reuse probes
remain pending the frozen gate, along with all other new RW probes.



A local close/reopen mode change also requires the published engine's fencing
resources to retire. Midge0.5.1 owns a runtime transaction guard in each returned
native transaction and moves its runtime plus directory/cloud lease into a
reaper when Engine drops. The lease stays owned until those old transactions
and workers retire. An authored explicitly local recovery control retains a
returned writer across Midge drop, requires another open to fail, then retires
the old handle and permits a recovered instance to select tracked mode. This is
pending executable evidence; dropping the Cassie wrapper alone is not a claim
that a still-live external native transaction has disappeared.



### Explicit nullable columns

`CREATE TABLE` and `ALTER TABLE ADD COLUMN` accept explicit `NULL` column syntax,
including repeated or named NULL clauses. The clause is equivalent to omitted
nullability; it creates no persistent constraint identity. Conflicting NULL and
NOT NULL, inline PRIMARY KEY, SERIAL or IDENTITY declarations return SQLSTATE
`42601` before publication. A table-level primary key may supply NOT NULL after
an explicit nullable column, matching PostgreSQL. A later ALTER may also add
NOT NULL to the originally nullable column.


### Selected bounded own-DDL catalog profile

RR SQL catalog rows compose the initial metadata view with this transaction's
selected DDL. A later current catalog overlay cannot replace the initial view:
that would import unrelated committed objects. The selected implementation uses
an admitted immutable DDL base and an exact private content comparison over the
thirteen maps published by `Catalog::publish_transaction_snapshot`. A controlled
delta copy inherits all twenty-two initial maps and applies only this
transaction's insertions, replacements and removals in those thirteen maps.
Container capacity affects admission and does not affect metadata equality;
floating metadata fields compare their bits. No public comparison trait is
added (Jev selection0.99).

The bounded RR catalog-write rule is deliberately conservative: every catalog
write-intent statement checks the current thirteen-map metadata against the
initial/own stable base, including referenced schemas and dependencies rather
than just keys it would change. A stale base returns `40001` before binding or
execution, including a stale `IF NOT EXISTS` attempt (Jev selections0.98 and1.00).
READ COMMITTED retains its existing behavior. Pure DML first-committer-wins
validation still permits disjoint row writers and never asserts a shared data
epoch. Ordinary descriptor/name lookup and authorization remain current,
layered with the transaction's own DDL.

This does not claim PostgreSQL's internal catalog-tuple MVCC. Pinned PostgreSQL
18.6 permits ALTER of a table created outside the RR view and can expose only
its own added attribute while retaining that attribute's original ordinal.
In-place/system-catalog details differ again for defaults and indexes. Those
stale-base tuple-mask cases, including PostgreSQL's successful stale no-op,
remain explicit pending obligations under #819/#833; a guarded rejection is not
a passing PostgreSQL parity case. The source selection creates no new durable
format or storage layer and does not qualify new runtime support before its
frozen gate.

SQL catalog own changes have command ownership as well as transaction ownership.
A top-level command pins its catalog owner across internal CTAS steps: PostgreSQL
CTAS counts its new target as absent in its source query, then sees it in the next
command. In an explicit RR extended protocol flow, Bind also pins the command's
own Data overlay and catalog owner. A later own mutation cannot enter an earlier
bound portal; a fresh command can see it. Actual pinned data/catalog portal
oracles establish both distinctions (Jev boundary selection0.99). Savepoint
recovery restores own catalog/cache owners without advancing the retained view.

The current source increment keeps a canonical private publication catalog
through temporary descriptor scopes. SQL catalog command owners compose only
the selected thirteen-map own delta; descriptor owners compose current metadata
with that same delta. Their caches use the overlay version and the pair of Main
and overlay versions respectively. Prepared descriptors are revalidated when an
own catalog stage exists, because the existing single version stamp cannot
represent both versions without collisions.

A private Bind owner carries the command's catalog and, when the compiled plan
requires Data, its COW own-row map. The connection separately admits retained
portal backing; owner clones retain those narrow leases through Close or worker
retirement. Constant queries avoid copying unrelated own payloads. RW RR bound
portals use the existing bounded materialized result path, including suspended
pages; genuinely read-only RR and READ COMMITTED keep their existing direct cursor paths. The current Execute
request supplies cancellation and deadline authority.

Controlled descriptor catalogs remain immutable. Scoped query and session
lookup aliases retain their controlled owner; sequence/default/TRUNCATE and
rollup publishers target the existing mutable transaction stage or Main instead.
Statement mutation forks publish their own metadata changes with their row
changes. Upsert candidate/default evaluation occurs once before the working base
is captured, and an owner wait reuses those prepared inputs. Full transaction
retirement and savepoint restoration discard stale session lookup owners.

At source checkpoint `87753170`, these implementations and their regression
probes remained pending the combined native gate, with the RW admission guard
still in place. The enabled candidate below supersedes that guard status. The
separate existing lifecycle gap for a newly staged SERIAL/identity sequence is
tracked by [#839](https://github.com/cntryl/cassie/issues/839). Published-image and
PostgreSQL 18.6 probes confirm that gap also affects READ COMMITTED; this source
increment does not claim it completed.


### Bounded `SET TRANSACTION ISOLATION` increment — 2026-11-11

Admit exactly `SET TRANSACTION ISOLATION LEVEL REPEATABLE READ` inside an
active explicit transaction before its first snapshot-taking statement and
before any savepoint. The command changes the transaction characteristic but
does not capture the snapshot; the next qualifying Parse, Bind, or Execute
acquires the selected RR view. After snapshot capture or savepoint creation,
reject the change with SQLSTATE `25001` and fail the transaction. A prior
savepoint can recover that failure and retains the earlier isolation setting.
Keep the default and `BEGIN` READ COMMITTED behavior unchanged.

This Cassie increment requires an explicit transaction block. Outside one,
`SET TRANSACTION` remains a deterministic `0A000` rejection. PostgreSQL 18.6
instead emits a `25P01` warning and completes the command as a no-op; warning
compatibility is not selected here. PostgreSQL 18.6 also rejects the command
after `SAVEPOINT` with `25001`, even before a snapshot, because the command
cannot run in a subtransaction; rollback to that savepoint recovers the block.
`SERIALIZABLE`, `DEFERRABLE`, comma-combined transaction modes, and other `SET
TRANSACTION` forms remain unsupported. The pinned oracle and Jev scope choices
are retained in ignored `target/v020-evidence/819/jev-set-transaction-*.json`.
This is a bounded #819 increment, not full transaction-profile qualification.

### Enabled RW candidate for the combined native gate

The v0.2 profile admits default and explicit READ WRITE
`BEGIN ... REPEATABLE READ`, plus changing READ ONLY to READ WRITE before the
first snapshot. SERIALIZABLE and RR DEFERRABLE remain unsupported. The bounded
`SET TRANSACTION ISOLATION` form above now covers the pre-snapshot #819
checkpoint; its other forms remain outside this increment.

A legal READ WRITE-to-READ ONLY change only tightens future write permission.
It cannot remove an already captured RW owner's row fence or own-row map.
Before capture, a writable savepoint mode also requires RW authority because
rollback can restore that mode. After capture, that authority remains fixed
through mode changes, savepoint rollback and release. A permanently read-only
view keeps the existing shared transaction owner and direct cursor path without
allocating a Bind frame. Pinned PostgreSQL 18.6 probes confirm the legal mode
changes and savepoint restoration used by the authored regressions.

Statement forks also carry their originating transaction generation. Publication
rejects an old fork after rollback and a new BEGIN, even when the row/catalog
before-images happen to match. This profile is enabled and qualified for
v0.2.0: the complete locked suite passed on PR #1242 (commit `d2486540a`,
12,022 passed) and the gates in the v0.2.0 qualification record pass.

The 2026-11-05 integration gate exposed ordinary projector writes consuming the
per-query numeric allowance through this independent shared tracker. The selected
amendment separates its explicit limit from `CASSIE_QUERY_MEMORY_BUDGET_BYTES`
(Jev choice 1.00). Snapshot/catalog ownership still reserves against each query's
budget, and shared history still rejects before publication when its own limit
is exhausted. This preserves writers staged before the first RR capture without
changing the memory limit of a bounded read or allocating unadmitted keys.

### Physical database-family publication authority

The 2026-11-05 source comparison found a Cassie coordination gap: schema
transactions participate in the new schema-family publication guard, while
physical database-family create/drop calls bypassed that same authority. These
lifecycle calls must acquire the existing schema-family guard with current
request controls and latch an unknown native outcome before releasing it. The
bootstrap path resolves the already-created schema family directly and must not
recurse through `ensure_families_ready`.

Jev selected this bounded participation repair at 1.00. It does not establish
engine-wide WAL quiescence or make unobserved native writers/background work
part of Cassie's guard. #1188 retains that broader published-API investigation;
an Internal WAL failure remains an error, never a retry license. Synchronized
native-call exclusion and recovery-quarantine probes qualify the adapter repair
before the concurrent local-storage/restart gate is rerun.

### Bootstrap lifetime and lifecycle replay

The public `bootstrap_families` and `ensure_families_ready` methods initialize
storage at most once per Midge instance. Initial callers serialize through one
bootstrap gate and retry after a failed initialization; initialization publishes
no cached layout on failure. Lifecycle journal replay runs only in that initial
phase, before ordinary database operations can be admitted. A later public
`bootstrap_families` call returns the initialized schema, default-data and temp
handles plus a fresh snapshot of the current database-family registry; it does
not replay journals belonging to live operations. Closing and reopening the
instance begins a new recovery phase. This is an instance-local boundary, not a
Midge WAL quiescence guarantee; #1188 remains open.

Jev selected one-time replay with fresh registry snapshots (choice 0.99). Its
0.53 residual-gap assessment requires synchronized probes of repeated bootstrap
while a database creation is staged, concurrent first admission, and retry after
failed initialization. The selected behavior is supported only after those
probes and the complete ordered gate execute successfully.
An interim adversarial review returned 0.51 for retry after partial initialization
and 0.44 for live create admission before initialization; authored probes exercise
both boundaries. These probes executed and passed in the full locked suite on
PR #1242 (commit `d2486540a`, 12,022 passed).

A physical family already visible under the schema publication gate may be
reused without issuing a create. Once a native create has been submitted, its
error remains an error even if a family with that name becomes visible. Midge
0.5.2 uses `InvalidArgument` for both duplicate and invalid names and supplies
no typed duplicate-create outcome that licenses converting a failed create to
success. An unknown outcome continues to latch recovery; an internal error is
not a retry or success signal. This rule also applies to initial fixed-family
creation.
