# Limited Procedures and CALL

Cassie's procedure surface is a narrow PostgreSQL-wire compatibility and administration contract.
It is not a stored-procedure business-logic platform.

## Supported Contract

- `CREATE PROCEDURE name(arguments) AS "body"`, `CALL name(arguments)`, and
  `DROP PROCEDURE` are supported.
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
- A `CALL` that ends with a statement timeout or a cancel has stored nothing, as for a direct
  statement. Once the body has stored its change, neither can fail the `CALL`.
- Arguments have names and Cassie SQL types. Calls require the declared arity and use positional argument binding:
  `$1` refers to the first declared argument, `$2` to the second, and so on.
- Each argument of `CALL` is an expression, computed before the body runs. As in PostgreSQL it
  takes no column (`42703`), subquery (`0A000`) or aggregate (`42803`).
- Procedure metadata and bodies persist through restart hydration. A procedure created before a
  clean restart remains callable afterward.
- Pgwire reports normal command metadata for the supported subset. The retained
  `tokio-postgres` compatibility test creates a procedure, invokes `CALL` with a bound parameter,
  and reads the resulting row.

## Unsupported Contract

Cassie deterministically rejects or does not parse these surfaces:

- PL/pgSQL and every other procedural language;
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
