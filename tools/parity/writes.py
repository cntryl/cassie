"""Time the write cases on Cassie and on PostgreSQL at two commit settings.

Cassie answers COMMIT before the data is synced. PostgreSQL makes the same
promise at `synchronous_commit = off`; its default, `on`, waits for the sync.
Both are shown, and every PostgreSQL number is named with its setting.
"""

from __future__ import annotations

from contextlib import contextmanager
from dataclasses import dataclass
from functools import partial
import multiprocessing
from queue import Empty
from time import monotonic, perf_counter_ns

from psycopg import ClientCursor, Connection, errors, pq
from psycopg._queries import PostgresQuery  # The pinned psycopg's own rewrite of `%s` and its values.
from psycopg.adapt import Transformer

from . import perf
from .workloads.model import Workload
from .write_cases import WRITTEN, Case, Copy, expected

# Decision (#2067): write cases are reported but do not decide parity. With True, parity also needs
# every write case to leave the right rows, and Cassie to match or beat PostgreSQL at
# `synchronous_commit = off` by the rule that the read queries use.
WRITES_DECIDE_PARITY = False

FETCH_ROWS = 5000
WORKER_TIMEOUT_SECONDS = 1800
COPY_CHUNK_BYTES = 128 * 1024  # What psycopg's own COPY writer sends at a time.


@dataclass(frozen=True)
class Arm:
    """A server with one commit setting; each arm writes its own tables."""

    name: str
    engine: str
    setting: str
    commit: str | None = None  # `synchronous_commit` to set; None leaves the server's default.


ARMS = (
    Arm("cassie", "cassie", "buffered"),
    Arm("postgres_off", "postgres", "synchronous_commit=off", "off"),
    Arm("postgres_default", "postgres", "synchronous_commit=on (default)"),
)


def arm_order(trial: int, case_index: int) -> tuple[Arm, ...]:
    """Rotate the arms, so that over three trials each takes every turn once."""
    turn = (trial + case_index) % len(ARMS)
    return ARMS[turn:] + ARMS[:turn]


def describe(error: Exception) -> str:
    return f"{getattr(error, 'sqlstate', None) or type(error).__name__}: {error}"


@contextmanager
def session(conninfo: str, arm: Arm, schema: str):
    """A cursor on a connection with the arm's commit setting verified."""
    with Connection.connect(conninfo, autocommit=True) as connection:
        cursor = connection.cursor()
        if arm.engine == "postgres":
            if arm.commit is not None:
                cursor.execute(f"SET synchronous_commit TO {arm.commit}", prepare=False)
            shown = cursor.execute("SHOW synchronous_commit", prepare=False).fetchone()[0]
            if shown != (arm.commit or "on"):
                raise RuntimeError(f"expected synchronous_commit={arm.commit or 'on'}, got {shown}")
        cursor.execute(f"SET search_path TO {schema}", prepare=False)
        yield cursor


def _require(result: pq.PGresult, status: pq.ExecStatus) -> None:
    if result.status != status:
        raise errors.error_from_result(result)


def _copy(pgconn: pq.PGconn, command: bytes, chunks: list[bytes]) -> pq.PGresult:
    """`COPY ... FROM STDIN` of bytes that are ready to send; returns its command result."""
    _require(pgconn.exec_(command), pq.ExecStatus.COPY_IN)
    for chunk in chunks:
        if pgconn.put_copy_data(chunk) != 1:
            raise RuntimeError("libpq did not take the COPY data")
    if pgconn.put_copy_end() != 1:
        raise RuntimeError("libpq did not end the COPY")
    result = pgconn.get_result()
    while pgconn.get_result() is not None:
        pass
    return result


def convert(pgconn: pq.PGconn, requests) -> list[list[tuple]]:
    """Turn requests into libpq calls on ready bytes, so that no client conversion is timed.

    Each request becomes `(send, expected row count, SQL)` for each of its
    exchanges. A statement with parameters is prepared here, once.
    """
    names: dict[tuple, bytes] = {}
    converted = []
    for request in requests:
        exchanges = []
        for step in request.steps:
            if isinstance(step, Copy):
                data = step.data.encode()
                chunks = [data[i:i + COPY_CHUNK_BYTES] for i in range(0, len(data), COPY_CHUNK_BYTES)]
                send = partial(_copy, pgconn, step.sql.encode(), chunks)
            elif not step.prepare:
                send = partial(pgconn.exec_, step.sql.encode())
            else:
                query = PostgresQuery(Transformer())
                query.convert(step.sql, step.params)
                statement = (query.query, query.types)
                if statement not in names:
                    names[statement] = f"w{len(names)}".encode()
                    _require(pgconn.prepare(names[statement], query.query, query.types), pq.ExecStatus.COMMAND_OK)
                send = partial(pgconn.exec_prepared, names[statement], query.params, query.formats)
            exchanges.append((send, step.rows, step.sql[:60]))
        converted.append(exchanges)
    return converted


def perform(exchanges: list[tuple]) -> float:
    """Send one converted request; check every answer and return the milliseconds the exchanges took."""
    start = perf_counter_ns()
    results = [send() for send, _, _ in exchanges]
    elapsed = (perf_counter_ns() - start) / 1_000_000
    for result, (_, rows, sql) in zip(results, exchanges):
        _require(result, pq.ExecStatus.COMMAND_OK)
        if rows is not None and result.command_tuples != rows:
            raise AssertionError(f"reported {result.command_tuples} rows, expected {rows}: {sql}")
    return elapsed


def drive(conninfo: str, arm: Arm, schema: str, case: Case, connection: int, samples: int,
          ready=lambda: None) -> list[float]:
    """Convert every request, warm up, wait until all connections are ready, then send
    the timed requests back to back."""
    with session(conninfo, arm, schema) as cursor:
        pgconn = cursor.connection.pgconn
        pgconn.nonblocking = 0  # Only libpq's blocking calls are used from here on.
        requests = convert(pgconn, (case.request(connection, number)
                                    for number in range(case.warmups + samples)))
        for exchanges in requests[:case.warmups]:
            perform(exchanges)
        ready()
        return [perform(exchanges) for exchanges in requests[case.warmups:]]


def _worker(barrier, results, arguments: tuple) -> None:
    try:
        results.put((drive(*arguments, ready=lambda: barrier.wait(WORKER_TIMEOUT_SECONDS)), None))
    except Exception as error:  # Report it to the parent and release the other connections.
        barrier.abort()
        results.put(([], describe(error)))


def _collect(workers: list, barrier, results) -> list[tuple]:
    """One outcome from each worker; give up when one stops without reporting."""
    outcomes, deadline = [], monotonic() + WORKER_TIMEOUT_SECONDS
    while len(outcomes) < len(workers):
        try:
            outcomes.append(results.get(timeout=1))
        except Empty:
            if monotonic() > deadline or any(worker.exitcode for worker in workers):
                barrier.abort()
                return [([], "a connection's process stopped without a result")]
    return outcomes


def measure(conninfo: str, arm: Arm, schemas: list[str], case: Case, samples: int) -> tuple[list, str | None]:
    """Time one arm; return its samples or what went wrong.

    Several connections each run in their own process, so that the client does
    not take turns between them.
    """
    if case.connections == 1:
        try:
            return drive(conninfo, arm, schemas[0], case, 0, samples), None
        except Exception as error:  # A refused or wrong answer is a result of the case.
            return [], describe(error)
    context = multiprocessing.get_context("spawn")
    barrier, results = context.Barrier(case.connections), context.Queue()
    workers = [context.Process(target=_worker, args=(barrier, results, (
        conninfo, arm, schemas[case.schema_of(number)], case, number, samples)))
        for number in range(case.connections)]
    for worker in workers:
        worker.start()
    try:
        outcomes = _collect(workers, barrier, results)
    finally:
        for worker in workers:
            worker.join(timeout=10)
            if worker.is_alive():
                worker.kill()
    # A broken barrier only says that another connection failed; report that failure.
    problems = sorted((problem for _, problem in outcomes if problem),
                      key=lambda problem: problem.startswith("BrokenBarrierError"))
    if problems:
        return [], problems[0]
    return [milliseconds for times, _ in outcomes for milliseconds in times], None


def row_problem(count: int, rows: list[tuple], wanted: list[tuple]) -> str | None:
    """Describe how a table differs from the rows it must hold, or None."""
    if count != len(wanted):
        return f"expected {len(wanted)} rows, got {count}"
    return perf.difference(sorted(rows), tuple(wanted))


def check_rows(cursor: ClientCursor, schemas: list[str], wanted: list[dict]) -> str | None:
    """Compare every written table with its expected rows, fetched in ranges of keys."""
    for schema, tables in zip(schemas, wanted):
        cursor.execute(f"SET search_path TO {schema}")
        for table, rows in tables.items():
            columns, key = ", ".join(WRITTEN[table]), WRITTEN[table][0]
            count = cursor.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[0]
            found = []
            for offset in range(0, len(rows), FETCH_ROWS):
                chunk = rows[offset:offset + FETCH_ROWS]
                found += cursor.execute(f"SELECT {columns} FROM {table} WHERE {key} >= %s AND {key} <= %s",
                                        (chunk[0][0], chunk[-1][0])).fetchall()
            if (problem := row_problem(count, found, rows)) is not None:
                return f"{schema}.{table}: {problem}"
    return None


def run_case(case: Case, conninfos: dict[str, str], order: tuple[Arm, ...], pairs: int) -> dict:
    """Load each arm's own tables, time the arms in `order`, then check the rows of each."""
    samples = case.samples(pairs)
    schemas = {arm.name: [f"w_{arm.name}_{case.name}_{n}" for n in range(case.schemas)] for arm in order}
    wanted = [expected(case, n, case.warmups + samples) for n in range(case.schemas)]
    record = {"samples": {arm.name: [] for arm in order}, "problems": {}}
    with _admin(conninfos["postgres"]) as postgres, _admin(conninfos["cassie"]) as cassie:
        cursors = {"postgres": postgres, "cassie": cassie}
        for arm in order:
            try:
                for number, schema in enumerate(schemas[arm.name]):
                    perf.load(cursors[arm.engine], Workload(schema, case.tables(number), ()),
                              analyze=arm.engine == "postgres")
            except Exception as error:
                record["problems"][arm.name] = f"load: {describe(error)}"
        for arm in order:
            if arm.name in record["problems"]:
                continue
            times, problem = measure(conninfos[arm.engine], arm, schemas[arm.name], case, samples)
            record["samples"][arm.name] = times
            if problem is not None:
                record["problems"][arm.name] = problem
        for arm in order:
            if arm.name in record["problems"]:
                continue
            try:
                problem = check_rows(cursors[arm.engine], schemas[arm.name], wanted)
            except Exception as error:
                problem = describe(error)
            if problem is not None:
                record["problems"][arm.name] = f"rows: {problem}"
    return record


@contextmanager
def _admin(conninfo: str):
    """The read comparison's client, to load tables and fetch their rows."""
    with Connection.connect(conninfo, autocommit=True, prepare_threshold=None,
                            cursor_factory=ClientCursor) as connection:
        yield connection.cursor()


def run(serve, cases, trials: int, pairs: int, log) -> dict:
    """Time each case on a fresh pair of servers, so that none inherits another's data or background work.

    `serve(order)` is a context manager that starts both servers in `order` and
    yields a connection string for each.
    """
    records = {case.name: [] for case in cases}
    for trial in range(trials):
        for index, case in enumerate(cases):
            log("writes", case.name, "trial", trial + 1)
            start = ("postgres", "cassie") if (trial + index) % 2 == 0 else ("cassie", "postgres")
            try:
                with serve(start) as conninfos:
                    record = run_case(case, conninfos, arm_order(trial, index), pairs)
            except Exception as error:  # Keep the other cases when one pair of servers fails.
                record = {"samples": {arm.name: [] for arm in ARMS},
                          "problems": {arm.name: f"run: {describe(error)}" for arm in ARMS}}
            for name, problem in record["problems"].items():
                log("writes", case.name, name, problem)
            records[case.name].append(record)
    return {case.name: summarize(case, records[case.name]) for case in cases}


def summarize(case: Case, trials: list[dict]) -> dict:
    """Pool a case's trials. An arm that failed in any trial gets no numbers."""
    problems = {}
    for trial in trials:
        for name, problem in trial["problems"].items():
            problems.setdefault(name, problem)
    pooled = {arm.name: None if arm.name in problems else
              perf.percentiles([ms for trial in trials for ms in trial["samples"][arm.name]])
              for arm in ARMS}
    cassie = pooled["cassie"]
    postgres = {}
    for arm in ARMS:
        if arm.engine != "postgres":
            continue
        theirs = pooled[arm.name]
        entry = dict(theirs or {"p50": None, "p95": None})
        for rank in ("p50", "p95"):
            entry[f"ratio_{rank}"] = cassie[rank] / theirs[rank] if cassie and theirs else None
        postgres[arm.setting] = entry
    passed = False
    if not problems:
        runs = [{case.name: {"cassie": t["samples"]["cassie"], "postgres": t["samples"]["postgres_off"]}}
                for t in trials]
        passed = perf.assess(runs)[case.name]["pass"]
    return {"rows_per_request": case.rows, "connections": case.connections,
            "separate_tables": case.separate_tables, "cassie": cassie, "postgres": postgres,
            "problems": problems, "pass": passed, "trials": trials}


def passes(results: dict) -> bool:
    """Whether the write cases let parity pass."""
    return not WRITES_DECIDE_PARITY or all(result["pass"] for result in results.values())


def table(results: dict) -> str:
    def percentiles(numbers: dict | None) -> str:
        if numbers is None or numbers["p50"] is None:
            return "FAILED"
        return f"{numbers['p50']:.3f}/{numbers['p95']:.3f}"

    decide = "decide" if WRITES_DECIDE_PARITY else "do not decide"
    lines = [f"\nwrites: cassie answers COMMIT before the data is synced; these cases {decide} parity",
             f"{'write case':36} {'postgres setting':31} {'postgres p50/p95 ms':>20} "
             f"{f'cassie ({ARMS[0].setting}) p50/p95 ms':>28} {'cassie/postgres p50/p95':>23}"]
    for name, result in results.items():
        for setting, theirs in result["postgres"].items():
            ratio = ("-" if theirs["ratio_p50"] is None
                     else f"{theirs['ratio_p50']:.2f}x/{theirs['ratio_p95']:.2f}x")
            lines.append(f"{name:36} {setting:31} {percentiles(theirs):>20} "
                         f"{percentiles(result['cassie']):>28} {ratio:>23}")
    lines.extend(f"  {name}: {arm}: {problem}"
                 for name, result in results.items() for arm, problem in result["problems"].items())
    return "\n".join(lines)
