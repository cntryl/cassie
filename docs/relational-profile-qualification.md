# Selected relational profile qualification

The v0.2 matrix covers queries for projector-maintained read models. The
qualified baseline is Cassie `1dc1f7b0452b715e69074a463ba513d4fd5624ac` on
macOS ARM64 with Midge 0.9.0 and local APFS storage. PostgreSQL 18.6 provided the
wire and SQL oracle. SQLite 3.54.0 checked the five portable result sets.
Both databases used disposable stores. Cassie and PostgreSQL were restarted
for the persisted JSONB reads. [Matrix evidence and commands](https://github.com/cntryl/cassie/issues/1742#issuecomment-7521820430)

The compared fields were decoded values, multiplicity, ordered rows, NULLs,
SQLSTATE, result labels, OIDs, typmods and explicit parameter descriptions.
Cassie and PostgreSQL matched in 136 fresh observations and six observations
after reopen. The nine intentional boundary observations below account for the
remaining comparisons across simple, prepared text and prepared binary modes.
EXPLAIN records the selected plans. The bounded index tests independently verify the work performed.

## Relational queries and binding

| Workload | Observed contract |
| --- | --- |
| Prepared dashboard | Owner 2 and score at least 20 returned `(22,80),(21,60)` in requested order. The six-row fixture used an authoritative collection scan. The independent selective partial-index tests exercised bounded index access and the matched row result. |
| Joined report | Grouped left join returned `(1,3,80),(2,3,150),(3,0,NULL)` as INT4, INT8 and INT8. The SQLite control returned the same values. |
| CTE and correlated reads | CTE with LEFT LATERAL returned `(1,11,40),(2,22,80),(3,NULL,NULL)`. The correlated scalar maximum was `40,80,NULL` and matched the SQLite control. |
| Set and window reads | `INTERSECT ALL` preserved `40,40,NULL`. Paginated count, LAG and running SUM returned `(12,6,40,80),(13,6,40,80),(21,6,0,60)`. Grouped window ranks returned `(1,3,2,1),(2,3,2,2)`. Both window result sets matched SQLite. |
| Errors and routine binding | Ambiguous column `42702`, unknown column `42703`, incomplete JOIN `42601`, check `23514`, foreign key `23503` and unique `23505` matched. The typed INT function returned 42 for 21. Boolean input and wrong arity returned `42883`. |
| Visibility and cancellation | An uncommitted write was visible to its session. A concurrent reader saw the row after commit. The locked suite's active scalar cancellation returned `57014` before any partial result and verified recovery on the same connection. |

[Selective index and fallback tests](../crates/cassie-e2e/tests/compatibility/lifecycle/indexes/included_partial_indexes.rs)
· [Scalar query wire tests](../crates/cassie-e2e/tests/pgwire_extended/subqueries/scalar_subqueries.rs)
· [Owner #1744](https://github.com/cntryl/cassie/issues/1744)

## Types and wire descriptors

Mixed INT2, INT4 NULL and INT8 VALUES resolved to INT8/OID 20. VARCHAR(5)
remained OID 1043 with typmod 9. NUMERIC(8,2) assignment returned `3.00` as
OID 1700 with typmod 524294. Invalid numeric input, over-length VARCHAR and
ragged arrays returned `22P02`, `22001` and `2202E` respectively.

The stored two-dimensional INT4 array kept lower bounds `[0:1][-2:-1]` and
its NULL element. Direct text and binary bindings of a two-dimensional array
preserved the default `[1:2][1:2]` bounds and its NULL element. The locked wire
suite separately verified custom-bound text and binary inputs. ARRAY(SELECT) returned
`{40,40,NULL}` and the array parameter and result identity was OID 1007.
Cassie declares this type with `INT[]`. Repeated `INT[][]` spelling returns
`0A000` across all three query modes. Same-type SMALLINT NTH_VALUE and LAG
returned OID 21 and SUM returned OID 20. A concrete BIGINT default paired with
a SMALLINT LAG input returned `42883` across all three modes.

[Native type contract](type-contract.md)
· [Custom-bound text input](../crates/cassie-e2e/tests/pgwire_extended/types/arrays/multidimensional_slices.rs)
· [Custom-bound binary input and restart](../crates/cassie-e2e/tests/pgwire_extended/types/arrays/index_queries/restart.rs)
· [Owner #1745](https://github.com/cntryl/cassie/issues/1745)

## JSONB ordering, recursion and indexes

Breadth- and depth-first SEARCH ordered JSONB `2`, `2.0` and `10` as
PostgreSQL did. CYCLE marked the second occurrence of equivalent numbers.
Text lineage used RECORD OID 2249 for breadth-first order and RECORD[] OID
2287 for depth order and cycle paths. Binary scalar outputs matched. Binary
anonymous record-array lineage returned `0A000` for each SEARCH mode.

JSONB equality returned IDs 1 and 2 and the ordered range returned 1, 2 and 3
before and after reopen. Cassie used the documented authoritative scan for
both predicates and ordering after the B-tree was built. PostgreSQL exercised
its index path. Cassie and PostgreSQL each returned `23505` when presented with
equivalent JSONB values during UNIQUE index creation and during a subsequent
indexed write. SQL JSONB GIN creation returned `0A000` in Cassie.

[JSONB support and uniqueness](feature-support.md)
· [Owner #1746](https://github.com/cntryl/cassie/issues/1746)

## Finite pattern predicates

Selected regex helpers, newline modes, capture and lookbehind matched
PostgreSQL. Quantified LIKE/ILIKE/regex matched for NULL, empty input,
subqueries and a decisive match before a malformed later pattern. SIMILAR TO
with an explicit escape retained the literal underscore. Malformed regex and
escape returned `2201B` and `22025`. A valid predicate on the same session
returned true. Parameter descriptions matched for the regex helper
`(25,25)`, SIMILAR TO `(25,25,25)` and LIKE ANY `(25,1009)`, each with
Boolean result OID 16.

The same baseline passed the locked native-regex and interpreted-ARE
cancellation witnesses, bounded argument/cache admission, result-size
refusal and cleanup. The cancellation witnesses require `57014`, zero
`DataRow` and zero `CommandComplete` frames, and same-session recovery.

[Pattern admission and cancellation record](testing/pattern-predicate-validation.md)
· [Owner #1747](https://github.com/cntryl/cassie/issues/1747)
