# Compatibility Probe Contract

> **Current operations constraint:** The GitHub Actions permission readback reports
> `enabled: true` (2026-10-30), but `AGENTS.md` prohibits enabling or dispatching workflows
> until the user explicitly changes that direction. Do not dispatch the archived external
> probe workflow. Local probes remain available, subject to their documented prerequisites.

Compatibility probes are opt-in external gates. They are not part of pull-request CI and a
successful probe certifies only the recorded workflow, client version, source revision, and
runtime profile.

## Dispatch

The [archived workflow at the frozen baseline](https://github.com/cntryl/cassie/blob/5f9bfd807d4e647401fbb8a587429c48425af61e/.github/workflows/compatibility-probes.yml) records this external dispatch interface. Current local coverage runs through `cargo test --locked --test compatibility`; externally provisioned runners retain the manifests specified below. The archived inputs are:

- `probe` (the Prisma and SQLAlchemy lanes have since been removed from the repository): `native`, `sqlx`, `diesel`, `prisma`, `sqlalchemy`, `psql`, `pgadmin-9.16`,
  `dbeaver-26.1.3`, or `catalog`;
- `run_external`: `true` only when the required client tools are available;
- `source_revision`: the full Cassie commit SHA being tested; the workflow fails unless it exactly
  matches the checked-out `HEAD`.

The archived workflow never accepts a password or other secret input. It starts Cassie with the test-only
in-memory fallback and uses loopback connections. External runs must retain only normalized,
secret-free stdout/stderr and the generated manifest.

## Pinned clients

| Probe | Pinned client/tool | Current repository status |
| --- | --- | --- |
| sqlx | sqlx `0.9` (dev-dependency of `cassie-e2e`) | In-process test `should_validate_sqlx_read_model_probe`; runs in the normal compatibility suite |
| Diesel | Diesel `2.2.6` with bundled libpq (`pq-sys 0.6.3`) | In-process test `should_validate_diesel_read_model_probe`; runs in the normal compatibility suite |
| psql | PostgreSQL 18 client utilities | `should_validate_psql_read_model_probe`; runs in the normal compatibility suite and fails when `psql` is not installed |
| pg_dump / pg_restore | PostgreSQL 18 client utilities (18.6 locally; the test asserts major version 18 because CI installs the latest 18.x from PGDG) | `should_round_trip_a_postgresql_18_6_dump_through_pgwire`; runs in the normal compatibility suite, fails when the tools are not installed, and currently fails on unsupported catalog queries (see below) |
| pgAdmin | pgAdmin `9.16` | Pinned normalized trace replay; live desktop gate is not provisioned or certified |
| DBeaver | DBeaver `26.1.3`, PostgreSQL JDBC `42.7.11` | Pinned normalized trace replay; live desktop gate is not provisioned or certified |

## Desktop trace replay

The `pgadmin-9.16` and `dbeaver-26.1.3` lanes validate the checked-in fixture digest, client and
driver identity, upstream source revision, required workflow coverage, SQL or protocol mode,
expected columns, row count, and deterministic SQLSTATE failures before replaying the fixture
against a temporary authenticated Cassie pgwire listener. The retained manifest records
`status=replay-passed` and `certification_status=unavailable`; trace replay is a prerequisite and
never a live-client certification claim.

Live password/TLS connection and reconnection, cancellation, native navigator/properties UI,
graphical plan rendering, and primary-key grid editing still require separately provisioned
pgAdmin and DBeaver desktop runners. No such repository runner is currently available, so those
gates and exact-revision live artifacts remain open.

## psql and tokio-postgres workflows

The selected psql 16.6 and tokio-postgres 0.7.18 read-model workflows cover
named table discovery, a join, commit and rollback, and a successful query on
the same backend after duplicate-key and missing-relation errors in
idle/autocommit mode. The named-schema case creates a schema and same-named
tables in that schema and `public`, sets `search_path` with the named schema
first, checks schema-filtered discovery and unqualified resolution, then
restores `public` and checks resolution again on the same backend. This is a
finite workflow check; it does not qualify failed explicit transactions,
savepoints, session-setting cache behavior, the remaining client matrix, or
full PostgreSQL wire parity.

## sqlx workflow

The `sqlx` lane runs in process against an owned loopback pgwire listener. It verifies supported information-schema discovery, prepared positional
parameters, a committed parameterized write, a parameterized join, rollback visibility,
and deterministic `23505` and `42P01` SQLSTATE mapping. It checks a successful read
on the same backend session after each error in idle/autocommit mode. It does not
qualify recovery inside a failed explicit transaction or after rollback to a savepoint.
It also creates a named schema with a same-named `public` relation, switches the
held connection to `search_path = compat_sqlx_named, public`, verifies scoped
discovery and named-schema resolution, then restores `public` and verifies the
public relation and backend identity.

This probe does not certify sqlx migrations, compile-time query macros, COPY, LISTEN/NOTIFY,
PostgreSQL extensions or internal catalogs, non-default isolation modes, replication, or full
PostgreSQL compatibility. A client-version change requires a new retained probe run.

## Diesel workflow

The `diesel` lane runs in process against an owned loopback pgwire listener. It verifies supported information-schema discovery, bound SQL
queries, a committed write, a parameterized join, rollback visibility, unique-violation
mapping, and deterministic missing-relation behavior. It checks a successful read on
the same backend session after each error in idle/autocommit mode. It does not
qualify recovery inside a failed explicit transaction or after rollback to a savepoint.
It also creates a named schema with a same-named `public` relation, switches the
same connection to a named-first search path, checks schema-filtered discovery
and unqualified resolution, then restores `public` and checks both resolution
and backend identity.

This probe does not certify Diesel migrations, schema generation, Diesel's typed query DSL,
COPY, LISTEN/NOTIFY, PostgreSQL extensions or internal catalogs, non-default isolation modes,
replication, or full PostgreSQL compatibility. A client-version change requires a new retained
probe run.

## Evidence

Each retained manifest records `probe`, client/tool versions, Cassie source revision, Rust or
runtime toolchain, deployment profile, workflow step, SQL or command shape, protocol mode,
expected columns and row shape, status (`passed`, `failed`, or `unavailable`), and normalized
diagnostics. Credentials, connection strings, and machine-specific paths must be redacted.

The supported contract is limited to connection, documented catalog/read-model queries,
parameters, prepared queries, bounded transactions, cancellation where implemented, and
deterministic SQLSTATEs. Unsupported isolation modes, PostgreSQL-internal catalogs/extensions,
GUI create/alter dialogs, migration parity, replication, and distributed behavior remain
explicitly outside the claim.

## pg_dump status

The `pg_dump` round trip is a strict test with no skip path. It currently fails because `pg_dump` reads
the `tableoid` system column from every catalog it queries (for example
`SELECT x.tableoid, x.oid, ... FROM pg_extension x`), and Cassie exposes no `tableoid` system column
on its catalog views. Further catalog queries are expected to follow once that is supported.
