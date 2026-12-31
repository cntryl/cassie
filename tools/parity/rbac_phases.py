"""Collect pgwire boundary counters for the paired RBAC and indexed-read diagnostics."""

from __future__ import annotations

from collections.abc import Callable
from contextlib import ExitStack
from dataclasses import asdict
import json
import os
from pathlib import Path
import platform
import re

import psycopg

from . import perf
from .docker import POSTGRES, POSTGRES_VERSION, WORKER_OBSERVATION_LABEL, Limits, build_cassie, docker, git
from .plan_cache_qualification import metrics_reader, queries, snapshot as plan_cache_snapshot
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
WORKER_FIELDS = (
    "workers", "workers_without_observation", "dispatch_to_start_elapsed_ns",
    "operation_elapsed_ns", "cleanup_elapsed_ns",
)
WIRE_CYCLE_COUNTER = "wire_cycle_observations"
WIRE_SPANS = (
    "decode_to_worker_return_ns", "worker_return_to_delivery_ns",
    "delivery_to_ready_write_ns", "ready_write_to_flush_ns",
)
WIRE_FRONTEND_READS = ("frontend_buffered_reads", "frontend_pending_reads")
WIRE_FRONTEND_TIMES = ("frontend_buffered_elapsed_ns", "frontend_pending_elapsed_ns")
WIRE_FIELDS = ("started", "completed", "incomplete", *WIRE_SPANS, "decode_to_ready_flush_ns",
               *WIRE_FRONTEND_READS, *WIRE_FRONTEND_TIMES)
WIRE_SNAPSHOT_ATTEMPTS = 4
FRONTEND = {
    "simple": ("query",),
    "prepared": ("bind", "describe", "execute", "sync"),
}


class CounterFault(RuntimeError):
    """A known counter validation failure with a locally constructed message."""


def error_identity(error: Exception) -> dict[str, str]:
    details = {"type": type(error).__name__}
    if isinstance(error, psycopg.Error) and error.sqlstate and re.fullmatch(r"[0-9A-Z]{5}", error.sqlstate):
        details["sqlstate"] = error.sqlstate
    return details


def snapshot(metrics: Callable[[], dict], *, observe_wire_cycles: bool = False) -> dict[str, dict]:
    raw = metrics()
    pgwire = raw.get("pgwire") if isinstance(raw, dict) else None
    if not isinstance(pgwire, dict):
        raise CounterFault("missing Cassie pgwire metrics")
    observed = {}
    for field in ("messages_total", *OPERATIONS.values()):
        counters = pgwire.get(field)
        if not isinstance(counters, dict):
            raise CounterFault(f"missing pgwire counter map {field}")
        if any(type(value) is not int or value < 0 for value in counters.values()):
            raise CounterFault(f"invalid pgwire counter in {field}")
        observed[field] = dict(counters)
    if "worker_observations" in pgwire:
        workers = pgwire["worker_observations"]
        if not isinstance(workers, dict):
            raise CounterFault("invalid pgwire worker observation map")
        phases = {}
        for label, counters in workers.items():
            if not isinstance(counters, dict) or any(
                type(counters.get(field)) is not int or counters[field] < 0 for field in WORKER_FIELDS
            ):
                raise CounterFault("missing or invalid pgwire worker phase counter")
            phases[label] = {field: counters[field] for field in WORKER_FIELDS}
        observed["worker_observations"] = phases
        try:
            observed["cache_observations"] = plan_cache_snapshot(lambda: raw)
        except RuntimeError as error:
            raise CounterFault("missing or invalid plan cache observations") from error
    if observe_wire_cycles and WIRE_CYCLE_COUNTER in pgwire:
        cycles = pgwire[WIRE_CYCLE_COUNTER]
        if not isinstance(cycles, dict) or cycles.keys() != FRONTEND.keys():
            raise CounterFault("missing or invalid pgwire wire cycle protocols")
        for counters in cycles.values():
            if not isinstance(counters, dict) or any(
                type(counters.get(field)) is not int or counters[field] < 0 for field in WIRE_FIELDS
            ):
                raise CounterFault("missing or invalid pgwire wire cycle counter")
        observed[WIRE_CYCLE_COUNTER] = {
            protocol: {field: counters[field] for field in WIRE_FIELDS}
            for protocol, counters in cycles.items()
        }
    return observed


def settled_wire_snapshot(metrics: Callable[[], dict], expected: tuple[str, int] | None = None) -> dict:
    """Read the terminal flush publication outside the client timer."""
    for _ in range(WIRE_SNAPSHOT_ATTEMPTS):
        current = snapshot(metrics, observe_wire_cycles=True)
        cycles = current.get(WIRE_CYCLE_COUNTER)
        if cycles is None:
            raise CounterFault("diagnostic image did not expose wire cycles")
        settled = all(cycle["started"] == cycle["completed"] + cycle["incomplete"] for cycle in cycles.values())
        if settled and (expected is None or cycles[expected[0]]["started"] >= expected[1]):
            return current
    raise CounterFault("pgwire wire cycles did not settle after the client received its replies")


def next_wire_snapshot(metrics: Callable[[], dict], baseline: dict, protocol: str, requests: int) -> dict:
    expected = baseline[WIRE_CYCLE_COUNTER][protocol]["started"] + requests
    return settled_wire_snapshot(metrics, (protocol, expected))


def counter_delta(before: dict, after: dict) -> dict:
    deltas = {}
    for field in ("messages_total", *OPERATIONS.values()):
        first, last = before[field], after[field]
        changes = {label: last.get(label, 0) - first.get(label, 0)
                   for label in sorted(first.keys() | last.keys())}
        if any(value < 0 for value in changes.values()):
            raise CounterFault(f"pgwire counter regressed in {field}")
        deltas[field] = changes
    labels = {label for field in OPERATIONS.values() for label in deltas[field]}
    operations = {
        label: {name: deltas[field].get(label, 0) for name, field in OPERATIONS.items()}
        for label in sorted(labels)
    }
    result = {
        "frontend_messages": {name: count for name, count in deltas["messages_total"].items() if count},
        "operations": {label: values for label, values in operations.items() if any(values.values())},
    }
    if ("worker_observations" in before) != ("worker_observations" in after):
        raise CounterFault("worker observations changed availability")
    if "worker_observations" in before:
        first, last = before["worker_observations"], after["worker_observations"]
        phases = {}
        for label in sorted(first.keys() | last.keys()):
            changes = {field: last.get(label, {}).get(field, 0) - first.get(label, {}).get(field, 0)
                       for field in WORKER_FIELDS}
            if any(value < 0 for value in changes.values()):
                raise CounterFault("pgwire worker phase counter regressed")
            if any(changes.values()):
                phases[label] = changes
        result["worker_observations"] = phases
        old_cache, new_cache = before["cache_observations"], after["cache_observations"]
        entries = "plan_cache.entries"
        cache_counters = {key: new_cache[key] - previous for key, previous in old_cache.items() if key != entries}
        if any(delta < 0 for delta in cache_counters.values()):
            raise CounterFault("pgwire plan cache counter regressed")
        result["cache_observations"] = {
            "counters": cache_counters,
            "plan_cache_entries": {"before": old_cache[entries], "after": new_cache[entries]},
        }
    if (WIRE_CYCLE_COUNTER in before) != (WIRE_CYCLE_COUNTER in after):
        raise CounterFault("wire cycle observations changed availability")
    if WIRE_CYCLE_COUNTER in before:
        first, last = before[WIRE_CYCLE_COUNTER], after[WIRE_CYCLE_COUNTER]
        cycles = {}
        for protocol in FRONTEND:
            changes = {field: last[protocol][field] - first[protocol][field] for field in WIRE_FIELDS}
            if any(value < 0 for value in changes.values()):
                raise CounterFault("pgwire wire cycle counter regressed")
            if any(changes.values()):
                cycles[protocol] = changes
        result[WIRE_CYCLE_COUNTER] = cycles
    return result


def validate_wire_cycles(cycles: dict, protocol: str, pairs: int) -> None:
    cycle = cycles.get(protocol, {})
    if (cycles.keys() != {protocol} or cycle.get("started") != pairs
            or cycle.get("completed") != pairs or cycle.get("incomplete") != 0):
        raise CounterFault("pgwire wire cycle completion disagrees with verified requests")
    if sum(cycle[phase] for phase in WIRE_SPANS) != cycle["decode_to_ready_flush_ns"]:
        raise CounterFault("pgwire wire cycle spans do not partition the total")
    # Dispatch peeks the tag, then reads the frame, for each subsequent message.
    expected_reads = 0 if protocol == "simple" else 2 * (len(FRONTEND[protocol]) - 1) * pairs
    if sum(cycle[field] for field in WIRE_FRONTEND_READS) != expected_reads:
        raise CounterFault("unexpected number of follow-on frontend reads")
    if sum(cycle[field] for field in WIRE_FRONTEND_TIMES) > cycle["decode_to_ready_flush_ns"]:
        raise CounterFault("follow-on frontend waits exceed the complete wire cycle")


def validate_counters(pgwire: dict, protocol: str, pairs: int) -> None:
    delta = pgwire["delta"]
    expected = {label: pairs for label in FRONTEND[protocol]}
    if delta["frontend_messages"] != expected:
        raise CounterFault(f"unexpected {protocol} frontend messages; expected {expected}")
    baseline = pgwire["before"]
    if not any(count > 0 and baseline[OPERATIONS["completed"]].get(label, 0) > 0
               and label in baseline[OPERATIONS["elapsed_ms"]]
               for label, count in baseline[OPERATIONS["started"]].items()):
        raise CounterFault("no completed pgwire operation observed before the measured batch")
    for label, observed in delta["operations"].items():
        if observed["errors"] or observed["join_failed"]:
            raise CounterFault("observed a pgwire operation error or join failure")
        if observed["started"] != observed["completed"]:
            raise CounterFault("pgwire started and completed counts disagree")
        if label not in pgwire["after"][OPERATIONS["elapsed_ms"]]:
            raise CounterFault("missing elapsed-ms counter for an observed pgwire operation")
    if "worker_observations" in delta:
        phases = delta["worker_observations"]
        operations = delta["operations"]
        for label in phases.keys() | operations.keys():
            observed = phases.get(label, {})
            if observed.get("workers", 0) != operations.get(label, {}).get("completed", 0):
                raise CounterFault("pgwire worker observation count disagrees with completed operations")
            if observed.get("workers_without_observation", 0):
                raise CounterFault("pgwire completed a worker without phase observations")
    if WIRE_CYCLE_COUNTER in delta:
        validate_wire_cycles(delta[WIRE_CYCLE_COUNTER], protocol, pairs)


def measure_batch(cursors: dict, query: Query, protocol: str, order: tuple[str, str],
                  metrics: Callable[[], dict], pairs: int, observe_wire_cycles: bool = False) -> dict:
    result = measure_paired_batch(
        cursors, query, protocol, order, {"cassie": metrics}, pairs,
        wire_observer="cassie" if observe_wire_cycles else None,
    )
    result["cassie_pgwire"] = result.pop("pgwire")["cassie"]
    if result.get("stage") in ("metrics_before", "metrics_after", "counter_validation"):
        result["engine"] = None  # Keep the single-Cassie receipt shape.
    return result


def measure_paired_batch(cursors: dict, query: Query, protocol: str, order: tuple[str, str],
                         metrics: dict[str, Callable[[], dict]], pairs: int, *,
                         wire_observer: str | None = None) -> dict:
    """Alternate checked requests and read counters outside timing."""
    pgwire = {side: {} for side in order if side in metrics}
    result = {"query": query.name, "protocol": protocol, "pairs": [], "pgwire": pgwire}
    stage, engine, position = "warmup", None, None
    before_warmup = None
    try:
        if wire_observer is not None:
            stage = "wire_metrics_before_warmup"
            before_warmup = settled_wire_snapshot(metrics[wire_observer])
            stage = "warmup"
        for position in range(1, perf.WARMUPS + 1):
            for engine in order if position % 2 else order[::-1]:
                perf.timed(cursors[engine], query, protocol)

        stage, engine, position = "metrics_before", None, None
        for engine, counters in pgwire.items():
            read = metrics[engine]
            if engine == wire_observer and before_warmup is not None:
                counters["before"] = next_wire_snapshot(read, before_warmup, protocol, perf.WARMUPS)
            else:
                counters["before"] = snapshot(read)
        stage = "measurement"
        for position in range(1, pairs + 1):
            request_order = order if position % 2 else order[::-1]
            pair = {"position": position, "engine_order": request_order, "ms": {}}
            result["pairs"].append(pair)
            for engine in request_order:
                pair["ms"][engine] = perf.timed(cursors[engine], query, protocol)

        stage, engine, position = "metrics_after", None, None
        for engine, counters in pgwire.items():
            read = metrics[engine]
            counters["after"] = (next_wire_snapshot(read, counters["before"], protocol, pairs)
                                 if engine == wire_observer else snapshot(read))
        stage = "counter_validation"
        for engine, counters in pgwire.items():
            counters["delta"] = counter_delta(counters["before"], counters["after"])
        for engine, counters in pgwire.items():
            validate_counters(counters, protocol, pairs)
    except perf.WorkloadAnswerMismatch as error:
        result.update(status="answer_mismatch", stage=stage, engine=engine, position=position,
                      error=error_identity(error))
    except psycopg.Error as error:
        result.update(status="query_error", stage=stage, engine=engine, position=position,
                      error=error_identity(error))
    except CounterFault as error:
        result.update(status="diagnostic_error", stage=stage, engine=engine, position=position,
                      error={**error_identity(error), "message": str(error)})
    except Exception as error:
        result.update(status="diagnostic_error", stage=stage, engine=engine, position=position,
                      error=error_identity(error))
    else:
        result["status"] = "complete"
        result["client_latency_ms"] = {
            engine: perf.percentiles([pair["ms"][engine] for pair in result["pairs"]]) for engine in order
        }
        if wire_observer is not None:
            cycle = pgwire[wire_observer]["delta"][WIRE_CYCLE_COUNTER][protocol]
            result["wire_cycle_mean_ns"] = {
                field: cycle[field] / pairs for field in (*WIRE_SPANS, "decode_to_ready_flush_ns", *WIRE_FRONTEND_TIMES)
            }
    return result


def image_identity(reference: str) -> dict:
    details = json.loads(docker("image", "inspect", reference))[0]
    labels = details["Config"].get("Labels") or {}
    return {"reference": reference, "id": details["Id"], "digests": details.get("RepoDigests"),
            "architecture": details["Architecture"], "os": details["Os"],
            "revision": labels.get("org.opencontainers.image.revision"),
            "worker_observations": labels.get(WORKER_OBSERVATION_LABEL) == "true"}


def selected_queries(workload: Workload) -> tuple[Query, Query]:
    permission = next(query for query in workload.queries if query.name == "users_with_permission")
    lookup, _ = queries(workload)
    return permission, lookup


def run_trial(image: str, profile: Limits, servers: Callable, workload: Workload, selected: tuple[Query, ...],
              trial: dict, observe_wire_cycles: bool) -> None:
    order = trial["engine_order"]
    with ExitStack() as stack:
        trial["stage"] = "start_servers"
        live, simple = servers(stack, image, profile, order, expose_cassie_rest=True)
        trial["stage"] = "open_prepared_sessions"
        prepared = {engine: stack.enter_context(
            stack.enter_context(psycopg.connect(server.conninfo(), autocommit=True)).cursor())
            for engine, server in live.items()}
        trial["stage"] = "load_rbac_fixture"
        for engine in order:
            perf.load(simple[engine], workload, analyze=engine == "postgres")
            perf.use_schema(prepared[engine], workload)
        trial["stage"] = "metrics_login"
        metrics = metrics_reader(live["cassie"])
        trial["stage"] = "measure_batches"
        cursors = {"simple": simple, "prepared": prepared}
        for query in selected:
            for protocol in perf.PROTOCOLS:
                trial["batches"].append(
                    measure_batch(cursors[protocol], query, protocol, order, metrics, PAIRS, observe_wire_cycles)
                )
        trial["stage"] = "cleanup"
    trial.pop("stage")


def run(image: str | None, output: Path, profile: Limits, servers: Callable) -> int:
    workload = rbac.build(1, 42)
    selected = selected_queries(workload)
    report = {
        "mode": "rbac_phases", "status": "incomplete", "profile": asdict(profile),
        "fixture": {"workload": workload.name, "seed": 42, "scale": 1},
        "queries": [{"name": query.name, "expected_rows": len(query.expected)} for query in selected],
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
            "activity_check": "a completed operation before measurement confirms recorder activity; measured labels may change",
            "worker_phases": "feature-enabled diagnostic builds record separate dispatch, body and cleanup sums in nanoseconds",
            "wire_cycle": "decoded Query or Bind through successful ReadyForQuery flush, partitioned at worker return, delivery return and ReadyForQuery write",
            "frontend_reads": "follow-on tag and frame waits within the cycle, counted once per future as ready on first poll or pending",
            "overlap": "frontend intervals and dispatcher/worker observations overlap wire cycle spans; keep their totals separate",
        },
    }
    output.mkdir(parents=True, exist_ok=True)
    path = output / "rbac-phases.json"
    setup_stage = "source_identity"
    try:
        report.update(revision=git("rev-parse", "HEAD"), tree=git("rev-parse", "HEAD^{tree}"))
        setup_stage = "select_cassie_image"
        image = image or build_cassie(observe_pgwire_workers=True)
        setup_stage = "pull_postgres_image"
        docker("pull", POSTGRES, timeout=600)
        setup_stage = "inspect_images"
        cassie, postgres = image_identity(image), image_identity(POSTGRES)
        report["images"] = {"cassie": cassie, "postgres": postgres}
        if (cassie["os"], cassie["architecture"]) != (postgres["os"], postgres["architecture"]):
            raise RuntimeError("Cassie and PostgreSQL images must have the same platform")
        for number in range(1, TRIALS + 1):
            order = ("postgres", "cassie") if number % 2 else ("cassie", "postgres")
            trial = {"number": number, "engine_order": order, "batches": [], "status": "incomplete"}
            report["trials"].append(trial)
            try:
                run_trial(cassie["id"], profile, servers, workload, selected, trial, cassie["worker_observations"])
            except Exception as error:
                trial["setup_or_transport_error"] = error_identity(error)
            else:
                if (len(trial["batches"]) == len(selected) * len(FRONTEND)
                        and all(batch["status"] == "complete" for batch in trial["batches"])):
                    if cassie["worker_observations"] and any(
                        "worker_observations" not in batch["cassie_pgwire"]["delta"] for batch in trial["batches"]
                    ):
                        trial["setup_or_transport_error"] = {"type": "CounterFault",
                                                             "message": "diagnostic image did not expose worker phases"}
                    else:
                        trial["status"] = "complete"
            setup_stage = "write_trial_receipt"
            path.write_text(json.dumps(report, indent=2) + "\n")
        if all(trial["status"] == "complete" for trial in report["trials"]):
            report["status"] = "complete"
    except Exception as error:
        report.update(setup_or_transport_stage=setup_stage, setup_or_transport_error=error_identity(error))
    path.write_text(json.dumps(report, indent=2) + "\n")
    return 0 if report["status"] == "complete" else 1
