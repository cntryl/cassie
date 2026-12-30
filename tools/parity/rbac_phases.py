"""Collect pgwire boundary counters for the paired RBAC and indexed-read diagnostics."""

from __future__ import annotations

from collections.abc import Callable
from contextlib import ExitStack
from dataclasses import asdict
import json
import os
from pathlib import Path
import platform
from subprocess import SubprocessError

import psycopg

from . import perf
from .columnar import error_details
from .docker import POSTGRES, POSTGRES_VERSION, Limits, build_cassie, docker, git
from .plan_cache_qualification import metrics_reader, queries
from .workloads import rbac
from .workloads.model import Query, Workload

TRIALS = 3
PAIRS = 100
OPERATIONS = {
    "started": "blocking_started_total",
    "completed": "blocking_completed_total",
    "errors": "blocking_error_total",
    "join_failed": "blocking_join_failed_total",
    "elapsed_ms": "blocking_elapsed_ms_total",
}
FRONTEND = {
    "simple": ("query",),
    "prepared": ("bind", "describe", "execute", "sync"),
}
TRANSPORT_ERRORS = (psycopg.Error, OSError, RuntimeError, SubprocessError, ValueError)


def snapshot(metrics: Callable[[], dict]) -> dict[str, dict[str, int]]:
    raw = metrics()
    pgwire = raw.get("pgwire") if isinstance(raw, dict) else None
    if not isinstance(pgwire, dict):
        raise RuntimeError("missing Cassie pgwire metrics")
    observed = {}
    for field in ("messages_total", *OPERATIONS.values()):
        counters = pgwire.get(field)
        if not isinstance(counters, dict):
            raise RuntimeError(f"missing pgwire counter map {field}")
        if any(type(value) is not int or value < 0 for value in counters.values()):
            raise RuntimeError(f"invalid pgwire counter in {field}")
        observed[field] = dict(counters)
    return observed


def counter_delta(before: dict, after: dict) -> dict:
    deltas = {}
    for field, first in before.items():
        last = after[field]
        changes = {label: last.get(label, 0) - first.get(label, 0)
                   for label in sorted(first.keys() | last.keys())}
        if any(value < 0 for value in changes.values()):
            raise RuntimeError(f"pgwire counter regressed in {field}")
        deltas[field] = changes
    labels = {label for field in OPERATIONS.values() for label in deltas[field]}
    operations = {
        label: {name: deltas[field].get(label, 0) for name, field in OPERATIONS.items()}
        for label in sorted(labels)
    }
    return {
        "frontend_messages": {name: count for name, count in deltas["messages_total"].items() if count},
        "operations": {label: values for label, values in operations.items() if any(values.values())},
    }


def measure_batch(cursors: dict, query: Query, protocol: str, order: tuple[str, str],
                  metrics: Callable[[], dict], pairs: int) -> dict:
    result = {"query": query.name, "protocol": protocol, "pairs": [], "cassie_pgwire": {}}
    pgwire = result["cassie_pgwire"]
    stage, engine, position = "warmup", None, None
    try:
        for position in range(1, perf.WARMUPS + 1):
            for engine in order if position % 2 else order[::-1]:
                perf.timed(cursors[engine], query, protocol)

        stage, engine, position = "metrics_before", None, None
        pgwire["before"] = snapshot(metrics)
        stage = "measurement"
        for position in range(1, pairs + 1):
            request_order = order if position % 2 else order[::-1]
            pair = {"position": position, "engine_order": request_order, "ms": {}}
            result["pairs"].append(pair)
            for engine in request_order:
                pair["ms"][engine] = perf.timed(cursors[engine], query, protocol)

        stage, engine, position = "metrics_after", None, None
        pgwire["after"] = snapshot(metrics)
        stage = "counter_validation"
        pgwire["delta"] = counter_delta(pgwire["before"], pgwire["after"])
        expected = {label: pairs for label in FRONTEND[protocol]}
        if pgwire["delta"]["frontend_messages"] != expected:
            raise RuntimeError(f"unexpected {protocol} frontend messages; expected {expected}")
    except AssertionError as error:
        result.update(status="answer_mismatch", stage=stage, engine=engine, position=position,
                      error=error_details(error))
    except psycopg.Error as error:
        result.update(status="query_error", stage=stage, engine=engine, position=position,
                      error=error_details(error))
    except (OSError, RuntimeError, ValueError) as error:
        result.update(status="diagnostic_error", stage=stage, engine=engine, position=position,
                      error=error_details(error))
    else:
        result["status"] = "complete"
        result["client_latency_ms"] = {
            engine: perf.percentiles([pair["ms"][engine] for pair in result["pairs"]]) for engine in order
        }
    return result


def image_identity(reference: str) -> dict:
    details = json.loads(docker("image", "inspect", reference))[0]
    labels = details["Config"].get("Labels") or {}
    return {"reference": reference, "id": details["Id"], "digests": details.get("RepoDigests"),
            "architecture": details["Architecture"], "os": details["Os"],
            "revision": labels.get("org.opencontainers.image.revision")}


def run_trial(image: str, profile: Limits, servers: Callable, workload: Workload, selected: tuple[Query, ...],
              trial: dict) -> None:
    order = trial["engine_order"]
    with ExitStack() as stack:
        live, simple = servers(stack, image, profile, order, expose_cassie_rest=True)
        prepared = {engine: stack.enter_context(
            stack.enter_context(psycopg.connect(server.conninfo(), autocommit=True)).cursor())
            for engine, server in live.items()}
        for engine in order:
            perf.load(simple[engine], workload, analyze=engine == "postgres")
            perf.use_schema(prepared[engine], workload)
        metrics = metrics_reader(live["cassie"])
        cursors = {"simple": simple, "prepared": prepared}
        for query in selected:
            for protocol in perf.PROTOCOLS:
                trial["batches"].append(measure_batch(cursors[protocol], query, protocol, order, metrics, PAIRS))


def run(image: str | None, output: Path, profile: Limits, servers: Callable) -> int:
    workload = rbac.build(1, 42)
    permission = next(query for query in workload.queries if query.name == "users_with_permission")
    lookup, _ = queries(workload)
    selected = (permission, lookup)
    report = {
        "mode": "rbac_phases", "status": "incomplete", "profile": asdict(profile),
        "fixture": {"workload": workload.name, "seed": 42, "scale": 1},
        "queries": [{"name": query.name, "sql": query.sql, "expected_rows": len(query.expected)}
                    for query in selected],
        "warmups_per_query_protocol": perf.WARMUPS, "measured_pairs_per_batch": PAIRS,
        "required_trials": TRIALS, "trials": [], "postgres_version": POSTGRES_VERSION,
        "host": {"system": platform.system(), "release": platform.release(), "machine": platform.machine(),
                 "github_run_id": os.environ.get("GITHUB_RUN_ID"),
                 "github_run_attempt": os.environ.get("GITHUB_RUN_ATTEMPT")},
        "client": {"python": platform.python_version(), "psycopg": psycopg.__version__,
                   "libpq_version": psycopg.pq.version()},
        "counter_contract": {
            "scope": "Cassie process-wide pgwire counters, bracketed once per warmed batch outside client timings",
            "resolution": "each blocking operation contributes whole elapsed milliseconds rounded down",
            "interpretation": "cumulative operation spans can overlap; zero elapsed does not imply zero work; no phase quantiles",
        },
    }
    output.mkdir(parents=True, exist_ok=True)
    path = output / "rbac-phases.json"
    try:
        report.update(revision=git("rev-parse", "HEAD"), tree=git("rev-parse", "HEAD^{tree}"))
        image = image or build_cassie()
        docker("pull", POSTGRES, timeout=600)
        cassie, postgres = image_identity(image), image_identity(POSTGRES)
        report["images"] = {"cassie": cassie, "postgres": postgres}
        if (cassie["os"], cassie["architecture"]) != (postgres["os"], postgres["architecture"]):
            raise RuntimeError("Cassie and PostgreSQL images must have the same platform")
        for number in range(1, TRIALS + 1):
            order = ("postgres", "cassie") if number % 2 else ("cassie", "postgres")
            trial = {"number": number, "engine_order": order, "batches": [], "status": "incomplete"}
            report["trials"].append(trial)
            try:
                run_trial(cassie["id"], profile, servers, workload, selected, trial)
            except TRANSPORT_ERRORS as error:
                trial["setup_or_transport_error"] = error_details(error)
            else:
                if (len(trial["batches"]) == len(selected) * len(FRONTEND)
                        and all(batch["status"] == "complete" for batch in trial["batches"])):
                    trial["status"] = "complete"
            path.write_text(json.dumps(report, indent=2) + "\n")
        if all(trial["status"] == "complete" for trial in report["trials"]):
            report["status"] = "complete"
    except TRANSPORT_ERRORS as error:
        report["setup_or_transport_error"] = error_details(error)
    path.write_text(json.dumps(report, indent=2) + "\n")
    return 0 if report["status"] == "complete" else 1
