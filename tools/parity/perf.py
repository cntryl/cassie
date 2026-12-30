"""Load the 14 workload queries, check their answers, and time them on both servers."""

from __future__ import annotations

from decimal import Decimal
from math import ceil, exp, log
from statistics import median
from time import perf_counter_ns

from psycopg import ClientCursor, Cursor, sql

from .workloads import accounting, rbac, sales
from .workloads.model import Query, Row, Workload

WARMUPS = 5
# One text message per request, and Bind/Describe/Execute of a server-side prepared statement.
PROTOCOLS = ("simple", "prepared")
INSERT_BATCH = 250


class WorkloadAnswerMismatch(AssertionError):
    """A checked workload read returned a different answer from the fixture."""


def workloads(modules=(sales, rbac, accounting)) -> list[Workload]:
    return [module.build(1, 42) for module in modules]


def load(cursor: ClientCursor, workload: Workload, *, analyze: bool,
         columnar_tables: frozenset[str] = frozenset()) -> None:
    """Create a schema, its indexes, then insert the rows, so inserts maintain indexes."""
    schema = sql.Identifier(workload.name)
    cursor.execute(sql.SQL("CREATE SCHEMA {}").format(schema))
    cursor.execute(sql.SQL("SET search_path TO {}").format(schema))
    for table in workload.tables:
        create = sql.SQL("CREATE TABLE {} ({})").format(sql.Identifier(table.name), sql.SQL(table.columns))
        if table.name in columnar_tables:
            create += sql.SQL(" USING columnar")
        cursor.execute(create)
        for index in table.indexes:
            cursor.execute(index)
    for table in workload.tables:
        insert = sql.SQL("INSERT INTO {} VALUES ").format(sql.Identifier(table.name))
        for offset in range(0, len(table.rows), INSERT_BATCH):
            rows = table.rows[offset:offset + INSERT_BATCH]
            row = sql.SQL("({})").format(sql.SQL(", ").join([sql.Placeholder()] * len(rows[0])))
            cursor.execute(insert + sql.SQL(", ").join([row] * len(rows)), [v for r in rows for v in r])
    if analyze:
        cursor.execute("ANALYZE")


def difference(actual: list[tuple], expected: tuple[Row, ...]) -> str | None:
    """Describe the first difference from the expected rows, or None."""
    for i, (received, wanted) in enumerate(zip(actual, expected)):
        if len(received) != len(wanted):
            return f"row {i + 1}: expected {len(wanted)} columns, got {len(received)}"
        for j, (value, goal) in enumerate(zip(received, wanted)):
            if type(goal) is int and type(value) is Decimal and value == goal:
                continue  # SUM(bigint) is NUMERIC on PostgreSQL; integer cents compare exactly.
            if type(value) is not type(goal) or value != goal:
                return f"row {i + 1}, column {j + 1}: expected {goal!r}, got {value!r}"
    if len(actual) != len(expected):
        return f"expected {len(expected)} rows, got {len(actual)}"
    return None


def use_schema(cursor: Cursor, workload: Workload) -> None:
    cursor.execute(sql.SQL("SET search_path TO {}").format(sql.Identifier(workload.name)))


def timed(cursor: Cursor, query: Query, protocol: str = "simple") -> float:
    """Run one checked request; return its milliseconds."""
    options = {"prepare": True} if protocol == "prepared" else {}
    start = perf_counter_ns()
    cursor.execute(query.sql, **options)
    rows = cursor.fetchall()
    elapsed = (perf_counter_ns() - start) / 1_000_000
    if (problem := difference(rows, query.expected)) is not None:
        raise WorkloadAnswerMismatch(f"{query.name}: {problem}")
    return elapsed


def check(cursors: dict[str, ClientCursor]) -> list[dict]:
    """Load every workload and check every query once on each server."""
    failures = []
    for workload in workloads():
        for engine, cursor in cursors.items():
            load(cursor, workload, analyze=engine == "postgres")
        for query in workload.queries:
            for engine, cursor in cursors.items():
                try:
                    timed(cursor, query)
                except Exception as error:  # Record and continue: correctness wants every failure.
                    failures.append({"engine": engine, "query": query.name, "error": str(error)})
    return failures


def trial(cursors: dict[str, dict[str, Cursor]], order: tuple[str, str], pairs: int) -> dict:
    """Load in `order`, then time each query with alternating request pairs.

    `cursors` holds one cursor per protocol and engine. The result holds the
    samples per protocol, query and engine.
    """
    samples = {protocol: {} for protocol in PROTOCOLS}
    for workload in workloads():
        for engine in order:
            load(cursors["simple"][engine], workload, analyze=engine == "postgres")
            use_schema(cursors["prepared"][engine], workload)
        for index, query in enumerate(workload.queries):
            times = {protocol: {engine: [] for engine in order} for protocol in PROTOCOLS}
            for request in range(WARMUPS + pairs):
                for protocol in PROTOCOLS:
                    for engine in order[::-1] if (index + request) % 2 else order:
                        elapsed = timed(cursors[protocol][engine], query, protocol)
                        if request >= WARMUPS:
                            times[protocol][engine].append(elapsed)
            for protocol in PROTOCOLS:
                samples[protocol][query.name] = times[protocol]
    return samples


def percentiles(values: list[float]) -> dict:
    return {"p50": median(values), "p95": sorted(values)[ceil(0.95 * len(values)) - 1]}


def matches(postgres: list[float], cassie: list[float]) -> bool:
    pg, ours = percentiles(postgres), percentiles(cassie)
    return ours["p50"] <= pg["p50"] and ours["p95"] <= pg["p95"]


def assess(trials: list[dict]) -> dict:
    """Per query: Cassie matches or beats PostgreSQL at p50 and p95 pooled over all
    trials and, with several trials, within at least two of them."""
    verdict = {}
    for name in trials[0]:
        runs = [t[name] for t in trials]
        pooled = {engine: [v for run in runs for v in run[engine]] for engine in ("postgres", "cassie")}
        wins = sum(matches(run["postgres"], run["cassie"]) for run in runs)
        verdict[name] = {
            "postgres": percentiles(pooled["postgres"]),
            "cassie": percentiles(pooled["cassie"]),
            "wins": wins,
            "pass": matches(pooled["postgres"], pooled["cassie"]) and wins >= min(2, len(runs)),
        }
    return verdict


def geomean(verdict: dict) -> dict:
    """Cassie's time over PostgreSQL's, as the geometric mean over the queries.

    It shows progress that the pass rule cannot; it decides nothing.
    """
    return {percentile: exp(sum(log(row["cassie"][percentile] / row["postgres"][percentile])
                                for row in verdict.values()) / len(verdict))
            for percentile in ("p50", "p95")}
