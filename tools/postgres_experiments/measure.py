"""Parity checks and sequential, end-to-end pgwire latency samples."""

from __future__ import annotations

from dataclasses import dataclass
from decimal import Decimal
from hashlib import sha256
import json
from math import ceil
from statistics import median
from time import perf_counter_ns

from psycopg import ClientCursor, Error

from .model import Query, Row


@dataclass(frozen=True)
class Target:
    name: str
    cursor: ClientCursor
    sql: str


def describe_error(error: Error) -> dict:
    return {
        "sqlstate": error.sqlstate,
        "message": error.diag.message_primary or str(error),
        "detail": error.diag.message_detail,
        "hint": error.diag.message_hint,
    }


def difference(actual: list[tuple], expected: tuple[Row, ...]) -> str | None:
    for i, (received, wanted) in enumerate(zip(actual, expected)):
        if len(received) != len(wanted):
            return f"row {i + 1}: expected {len(wanted)} columns, got {len(received)}"
        for j, (value, goal) in enumerate(zip(received, wanted)):
            if type(goal) is int and type(value) is Decimal and value.is_finite() and value == goal:
                # SUM(bigint) returns NUMERIC on PostgreSQL. Compare integer cents exactly.
                continue
            if type(value) is not type(goal) or value != goal:
                return f"row {i + 1}, column {j + 1}: expected {goal!r}, got {value!r}"
    if len(actual) != len(expected):
        return f"expected {len(expected)} rows, got {len(actual)}"
    return None


def check(
    target: Target, expected: tuple[Row, ...], phase: str
) -> tuple[dict, float]:
    try:
        start = perf_counter_ns()
        target.cursor.execute(target.sql)
        rows = target.cursor.fetchall()
        elapsed_ms = (perf_counter_ns() - start) / 1_000_000
    except Error as error:
        return {"status": "error", "phase": phase, **describe_error(error)}, 0
    mismatch = difference(rows, expected)
    if mismatch is not None:
        return {"status": "mismatch", "phase": phase, "message": mismatch}, 0
    return {"status": "verified"}, elapsed_ms


def plans(target: Target, engine: dict, *, include_estimate: bool) -> None:
    modes = ("EXPLAIN", "EXPLAIN ANALYZE") if include_estimate else ("EXPLAIN ANALYZE",)
    for mode in modes:
        key = mode.lower().replace(" ", "_")
        try:
            target.cursor.execute(f"{mode} {target.sql}")
            engine[key] = [row[0] for row in target.cursor.fetchall()]
        except Error as error:
            engine[f"{key}_error"] = describe_error(error)


def compare(
    query: Query,
    targets: tuple[Target, Target],
    *,
    warmups: int,
    samples: int,
    explain: bool,
    reverse_first: bool = False,
) -> dict:
    engines = {
        target.name: check(target, query.expected, "verification")[0] for target in targets
    }
    result = {
        "query": query.name,
        "control": targets[0].name,
        "candidate": targets[1].name,
        "sql": {target.name: target.sql for target in targets},
        "expected_rows": len(query.expected),
        "expected_rows_preview": query.expected[:5],
        "expected_sha256": sha256(json.dumps(query.expected).encode("utf-8")).hexdigest(),
        "engines": engines,
        "status": "failed",
    }
    failures = [target for target in targets if engines[target.name]["status"] != "verified"]
    if failures:
        if explain:
            for target in failures:
                plans(target, engines[target.name], include_estimate=True)
        return result

    timings: dict[str, list[float]] = {target.name: [] for target in targets}
    for phase, count in (("warmup", warmups), ("timing", samples)):
        for index in range(count):
            order = targets[::-1] if (index + reverse_first) % 2 else targets
            for target in order:
                verification, elapsed_ms = check(target, query.expected, phase)
                if verification["status"] != "verified":
                    engines[target.name] = verification
                    if explain:
                        plans(target, verification, include_estimate=True)
                    return result
                if phase == "timing":
                    timings[target.name].append(elapsed_ms)

    result["status"] = "passed"
    if samples:
        for name, values in timings.items():
            engines[name].update(
                samples_ms=values, median_ms=median(values), p95_ms=sorted(values)[ceil(0.95 * samples) - 1]
            )
        control, candidate = (target.name for target in targets)
        result["comparison"] = {
            "control": control,
            "candidate": candidate,
            "control_over_candidate_median": engines[control]["median_ms"]
            / engines[candidate]["median_ms"],
        }
    if explain:
        for target in targets:
            plans(target, engines[target.name], include_estimate=False)
    return result
