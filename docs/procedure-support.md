# Limited Procedures and CALL

Cassie's procedure surface is a narrow PostgreSQL-wire compatibility and administration contract.
It is not a stored-procedure business-logic platform.

## Supported Contract

- `CREATE PROCEDURE name(arguments) [LANGUAGE sql] AS body`, `CALL name(arguments)`, and
  `DROP PROCEDURE` are supported.
- The body is a string (`'...'` or `$$...$$`), text in double quotes, or unquoted text. The same
  forms and clauses apply to `CREATE FUNCTION name(arguments) RETURNS type`, which also takes
  `IMMUTABLE`, `STABLE` or `VOLATILE`. As in PostgreSQL the clauses come in any order; a clause
  after the body needs a quoted body.
- `LANGUAGE sql` may be written in any case or quoted (`'sql'`, `"sql"`). `plpgsql`, `c` and
  `internal` are `0A000`, another name is `42704`, a clause written twice is `42601` and a
  volatility on a procedure is `42P13`. Every routine is SQL: `pg_proc.prolang` joins
  `pg_language.oid`.
- `DROP PROCEDURE` and `DROP FUNCTION` take one name or a comma-separated list, each with or
  without the argument types (`DROP FUNCTION f(int, text)`). A name whose argument types no
  routine has is `42883`, or a NOTICE under `IF EXISTS`; a list drops nothing when one name is
  missing without `IF EXISTS`.
- A body cannot be `CREATE TABLE ... AS`: `CREATE PROCEDURE` refuses it (`0A000`), and a `CALL` of a
  procedure stored by an earlier version says the same. The `IF NOT EXISTS` form is accepted: it
  runs while its table is there and says the same when it would have to create it.
- A body is exactly one single Cassie SQL statement. The statement is parsed and bound when the
  procedure is created, and executed through the same resource controls and authorization checks
  as a direct statement when called.
- In a transaction, the body runs as a statement of that transaction: it commits and rolls back with
  it, also to a savepoint, and a read-only transaction refuses a body that writes (`25006`).
- A `CALL` that ends with a statement timeout or a cancel has stored nothing, as for a direct
  statement. Once the body has stored its change, neither can fail the `CALL`.
- An error in the body is the error of the `CALL`: the SQLSTATE, message and fields are those of
  the statement that failed (a duplicate key is `23505`). A `CALL` of a name that no procedure has
  with that many arguments is `42883`.
- Arguments have names and Cassie SQL types. Calls require the declared arity and use positional argument binding:
  `$1` refers to the first declared argument, `$2` to the second, and so on.
- A body may also name its arguments, as in PostgreSQL: a name is the column where a query level
  of the body has one (also a row identity, a relation's own name or an output column that a sort
  or group key names), and the argument otherwise. `procedure.argument` reaches an argument that a
  column hides. A name beside a relation whose columns are not known stays a column.
- Each argument of `CALL` is an expression, computed before the body runs. As in PostgreSQL it
  takes no column (`42703`), subquery (`0A000`) or aggregate (`42803`).
- Procedure metadata and bodies persist through restart hydration. A procedure created before a
  clean restart remains callable afterward.
- Pgwire reports normal command metadata for the supported subset. The retained
  `tokio-postgres` compatibility test creates a procedure, invokes `CALL` with a bound parameter,
  and reads the resulting row.

## Unsupported Contract

Cassie deterministically rejects or does not parse these surfaces:

- PL/pgSQL and every other procedural language, apart from the `IF` and `EXCEPTION` blocks of `DO`
  (see [Feature support](feature-support.md));
- triggers and trigger invocation;
- dynamic SQL such as procedural `EXECUTE`;
- transaction control inside a procedure body;
- direct or indirect recursion; and
- multi-statement application workflows or any general business-logic platform.

These are intentional product boundaries, not missing PostgreSQL syntax scheduled implicitly for
implementation. Applications should keep orchestration and business logic in application code and
use transactions through the normal pgwire statement flow.

## Evidence

- `executor_commands` in `tests/executor.rs` covers argument
  substitution, execution after restart, transaction control rejection, recursive-call rejection,
  and the published unsupported-language boundary.
- `compatibility_matrix` in `tests/compatibility.rs` covers the supported create/call/read workflow
  through `tokio-postgres`.
