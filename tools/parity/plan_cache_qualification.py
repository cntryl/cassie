"""Check read-plan reuse across a controlled unrelated projection writer."""

from __future__ import annotations

import argparse
from collections.abc import Callable
from contextlib import ExitStack
from dataclasses import asdict
from http.cookies import SimpleCookie
import json
from pathlib import Path
from subprocess import SubprocessError
from time import perf_counter_ns
from urllib.error import URLError
from urllib.request import Request

from psycopg import ClientCursor, Error

from .__main__ import PROFILE
from .columnar import error_details
from ..pgwire_dispatch_diagnose import METRICS_OPENER, SESSION_TOKEN
from .docker import LOOPBACK, USER, Server, build_cassie, docker, git, start
from .perf import difference, load, percentiles
from .workloads import rbac
from .workloads.model import Query

ACTIONS = ("idle", "commit", "rollback")
DEFAULT_CYCLES = 15
METRIC_FIELDS = {
    "plan_cache": ("hits", "misses", "entries"),
    "query_cache": ("l1_hits", "l1_misses", "l2_hits", "l2_misses", "candidate_promotions"),
    "execution_result_cache": ("hits",),
}


def queries(workload=None) -> tuple[Query, Query]:
    workload = workload or rbac.build(1, 42)
    absent = next(query for query in workload.queries if query.name == "user_without_membership")
    lookup = Query("user_lookup", "SELECT id, name FROM rbac_users WHERE id = 1 ORDER BY id, name",
                   ((1, "user-000001"),))
    return lookup, absent


def metrics_reader(server: Server) -> Callable[[], dict]:
    """Authenticate once to the isolated server and keep its cookie out of the receipt."""
    if server.engine != "cassie" or not server.rest_port:
        raise RuntimeError("a disposable Cassie REST endpoint is required")
    base = f"http://{LOOPBACK}:{server.rest_port}"
    login = Request(
        f"{base}/api/v1/auth/login",
        data=json.dumps({"username": USER, "password": server.password}).encode(),
        headers={"Content-Type": "application/json"},
    )
    try:
        with METRICS_OPENER.open(login, timeout=5) as response:
            cookies = SimpleCookie()
            for header in response.headers.get_all("Set-Cookie", []):
                cookies.load(header)
        session = cookies.get("cassie_session")
        if session is None or not SESSION_TOKEN.fullmatch(session.value):
            raise RuntimeError("missing Cassie metrics session")
    except (URLError, OSError, ValueError) as error:
        raise RuntimeError("Cassie metrics login failed") from error

    def read() -> dict:
        request = Request(f"{base}/metrics")
        request.add_unredirected_header("Cookie", f"cassie_session={session.value}")
        try:
            with METRICS_OPENER.open(request, timeout=5) as response:
                return json.load(response)
        except (URLError, OSError, ValueError) as error:
            raise RuntimeError("Cassie metrics read failed") from error

    return read


def snapshot(metrics: Callable[[], dict]) -> dict:
    """Select only counters exposed by the authenticated Cassie metrics schema."""
    raw = metrics()
    if not isinstance(raw, dict) or any(not isinstance(raw.get(group), dict) for group in METRIC_FIELDS):
        raise RuntimeError("missing plan-cache metrics")
    counters = {f"{group}.{name}": raw[group][name] for group, names in METRIC_FIELDS.items()
                for name in names if name in raw.get(group, {})}
    if len(counters) != sum(len(names) for names in METRIC_FIELDS.values()):
        raise RuntimeError("missing plan-cache metrics")
    if any(type(value) is not int or value < 0 for value in counters.values()):
        raise RuntimeError("invalid plan-cache counter")
    if counters["execution_result_cache.hits"] != 0:
        raise RuntimeError("unexpected execution result cache hits")
    return counters


def millis(start: int) -> float:
    return (perf_counter_ns() - start) / 1_000_000


def writer_action(writer: ClientCursor, action: str, event_id: int) -> dict:
    if action == "idle":
        return {}
    stages = (
        ("begin", "BEGIN", None),
        ("insert", "INSERT INTO projection_events VALUES (%s, 'active')", (event_id,)),
        (action, action.upper(), None),
    )
    durations = {}
    try:
        for name, statement, params in stages:
            started = perf_counter_ns()
            writer.execute(statement, params)
            durations[name] = millis(started)
    except Error:
        writer.execute("ROLLBACK")
        raise
    return durations


def read_once(reader: ClientCursor, query: Query, metrics: Callable[[], dict] | None) -> dict:
    before = snapshot(metrics) if metrics else {}
    started = perf_counter_ns()
    try:
        reader.execute(query.sql)
        rows = reader.fetchall()
    except Error as error:
        return {"status": "query_error", "error": error_details(error)}
    elapsed = millis(started)
    after = snapshot(metrics) if metrics else {}
    mismatch = difference(rows, query.expected)
    entries = {"before": before.pop("plan_cache.entries", None),
               "after": after.pop("plan_cache.entries", None)}
    if before.keys() != after.keys():
        raise RuntimeError("plan-cache counter schema changed")
    delta = {key: after[key] - value for key, value in before.items()}
    if any(value < 0 for value in delta.values()):
        raise RuntimeError("plan-cache counter regressed")
    return {"status": "mismatch" if mismatch else "pass", "ms": elapsed, "rows": rows,
            "difference": mismatch, "cache_delta": delta, "cache_entries": entries}


def run_cycles(reader: ClientCursor, writer: ClientCursor, cases: tuple[Query, ...],
               repetitions: int, metrics: Callable[[], dict] | None = None) -> dict:
    cycles = []
    expected_events = []
    for query in cases:
        for cycle in range(repetitions):
            # Rotate the action order to avoid assigning one action every first slot.
            for action in ACTIONS[cycle % len(ACTIONS):] + ACTIONS[:cycle % len(ACTIONS)]:
                if cycles and cycles[-1].get("status") == "metrics_error":
                    break
                event_id = len(cycles) + 1
                trial = {"query": query.name, "action": action, "cycle": cycle + 1,
                         "event_id": event_id, "expected": query.expected}
                cycles.append(trial)
                warmup = [read_once(reader, query, None) for _ in range(3)]
                if any(read["status"] != "pass" for read in warmup):
                    trial.update(status="warmup_error", warmup=warmup, reads=[])
                    continue
                try:
                    trial["writer_ms"] = writer_action(writer, action, event_id)
                except Error as error:
                    trial.update(status="writer_error", error=error_details(error), reads=[])
                    continue
                if action == "commit":
                    expected_events.append((event_id, "active"))
                reads = []
                try:
                    for position in range(1, 4):
                        reads.append({"position": position, **read_once(reader, query, metrics)})
                except RuntimeError as error:
                    trial.update(status="metrics_error", failed_read_position=position,
                                 error=error_details(error), reads=reads)
                    break
                trial.update(status="pass" if all(read["status"] == "pass" for read in reads)
                             else "read_failure", reads=reads)

    verification = {"expected": expected_events}
    try:
        writer.execute("SELECT id, state FROM projection_events ORDER BY id")
        published = writer.fetchall()
    except Error as error:
        verification.update(status="query_error", error=error_details(error))
    else:
        problem = difference(published, tuple(expected_events))
        verification.update(status="mismatch" if problem else "pass",
                            rows=published, difference=problem)
    summary = {}
    for query in cases:
        summary[query.name] = {}
        for action in ACTIONS:
            samples = [read for trial in cycles if trial["query"] == query.name
                       and trial["action"] == action and trial["status"] == "pass"
                       for read in trial["reads"]]
            segments = {}
            for segment, first in (("first", True), ("steady", False)):
                values = [read["ms"] for read in samples if (read["position"] == 1) == first]
                segments[segment] = percentiles(values) if values else None
                if values and metrics:
                    selected = [read for read in samples if (read["position"] == 1) == first]
                    segments[segment]["cache_totals"] = {
                        key: sum(read["cache_delta"][key] for read in selected)
                        for key in selected[0]["cache_delta"]
                    }
            summary[query.name][action] = segments
    sampled = any(read.get("cache_delta") for trial in cycles for read in trial["reads"])
    counter_status = ("sampled" if sampled else "no recognized counters returned") if metrics else (
        "unavailable on parity Docker transport"
    )
    return {"cycles": cycles, "summary": summary,
            "cache_counters": counter_status,
            "retained_plan_bytes": "unavailable in Cassie metrics",
            "writer_verification": verification,
            "pass": verification["status"] == "pass"
            and all(trial["status"] == "pass" for trial in cycles)}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cassie-image", help="existing Cassie image; default builds HEAD")
    parser.add_argument("--output", type=Path, default=Path("target/plan-cache-qualification.json"))
    args = parser.parse_args()
    report = {"profile": asdict(PROFILE), "seed": 42, "scale": 1, "pass": False}
    try:
        report["revision"] = git("rev-parse", "HEAD")
        image = args.cassie_image or build_cassie()
        details = json.loads(docker("image", "inspect", image))[0]
        labels = details["Config"].get("Labels") or {}
        report.update(cassie_image=image, cassie_image_id=details["Id"],
                      cassie_image_revision=labels.get("org.opencontainers.image.revision"),
                      architecture=details["Architecture"])
        with ExitStack() as stack:
            server = start(stack, "cassie", details["Id"], PROFILE, expose_rest=True)
            reader = stack.enter_context(stack.enter_context(server.connect()).cursor())
            writer = stack.enter_context(stack.enter_context(server.connect()).cursor())
            workload = rbac.build(1, 42)
            load(reader, workload, analyze=False)
            writer.execute("SET search_path TO rbac")
            writer.execute("CREATE TABLE projection_events (id INTEGER PRIMARY KEY, state TEXT NOT NULL)")
            report.update(run_cycles(reader, writer, queries(workload), DEFAULT_CYCLES, metrics_reader(server)))
    except (Error, OSError, RuntimeError, SubprocessError) as error:
        report["pass"] = False
        report["setup_or_transport_error"] = error_details(error)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2, default=str) + "\n")
    return 0 if report["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
