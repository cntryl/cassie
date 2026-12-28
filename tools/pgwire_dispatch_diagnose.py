"""Compare checked simple and extended pgwire requests on an isolated Linux server."""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from enum import Enum
from ipaddress import ip_address
import json
import os
from pathlib import Path
import platform
import re
from threading import Event
from time import perf_counter_ns
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener

SWITCH_FIELDS = ("voluntary_ctxt_switches", "nonvoluntary_ctxt_switches")
WORKER_ELAPSED_FIELDS = (
    "dispatch_to_start_elapsed_ns",
    "operation_elapsed_ns",
    "cleanup_elapsed_ns",
)
PROTOCOLS = ("simple", "extended")
QUERY = b"SELECT 1"
SESSION_TOKEN = re.compile(r"[A-Za-z0-9_.-]+")



class _ValidationCode(Enum):
    THREAD_IDENTITY_CHANGED = "thread_identity_changed"
    COUNTER_REGRESSION = "counter_regression"
    FRONTEND_MESSAGE_MISMATCH = "frontend_message_mismatch"


class _ObservationValidationError(ValueError):
    def __init__(self, code: _ValidationCode, detail: str):
        super().__init__(detail)
        self.code = code


class NoMetricsRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


METRICS_OPENER = build_opener(ProxyHandler({}), NoMetricsRedirect())


def validate_metrics_url(url: str) -> None:
    parsed = urlsplit(url)
    if parsed.username is not None or parsed.password is not None or not parsed.hostname:
        raise ValueError("metrics URL must identify the server without credentials")
    if parsed.scheme == "https":
        return
    if parsed.scheme == "http":
        try:
            if ip_address(parsed.hostname).is_loopback:
                return
        except ValueError:
            pass
    raise ValueError("metrics URL requires HTTPS or a literal loopback HTTP address")


def thread_switches(tasks: Path) -> dict[tuple[int, int, str], tuple[int, int]]:
    """Read Linux task counters keyed by thread ID, start time and comm name."""
    counts = {}
    for task in tasks.iterdir():
        # The executable name can contain spaces and closing parentheses.
        start_time = int((task / "stat").read_text().rsplit(")", 1)[1].split()[19])
        status = dict(line.split(":", 1) for line in (task / "status").read_text().splitlines())
        voluntary, involuntary = (int(status[field]) for field in SWITCH_FIELDS)
        counts[(int(task.name), start_time, status["Name"].strip())] = voluntary, involuntary
    if not counts:
        raise ValueError("no Linux server thread counters found")
    return counts


def switches_by_thread_name(before: dict, after: dict) -> dict:
    if before.keys() != after.keys():
        raise _ObservationValidationError(
            _ValidationCode.THREAD_IDENTITY_CHANGED,
            "server thread identities changed during the arm",
        )
    groups = {}
    for identity, (old_voluntary, old_involuntary) in before.items():
        new_voluntary, new_involuntary = after[identity]
        if new_voluntary < old_voluntary or new_involuntary < old_involuntary:
            raise _ObservationValidationError(
                _ValidationCode.COUNTER_REGRESSION, f"thread {identity[0]} counter went backwards",
            )
        name = identity[2] if len(identity) == 3 else "unknown"
        group = groups.setdefault(name, {"threads": 0, "voluntary": 0, "involuntary": 0})
        group["threads"] += 1
        group["voluntary"] += new_voluntary - old_voluntary
        group["involuntary"] += new_involuntary - old_involuntary
    return groups


def switch_totals(groups: dict) -> tuple[int, int]:
    return (sum(group["voluntary"] for group in groups.values()),
            sum(group["involuntary"] for group in groups.values()))


def switch_delta(before: dict, after: dict) -> tuple[int, int]:
    return switch_totals(switches_by_thread_name(before, after))


def runtime_metrics(url: str, token: str) -> dict:
    validate_metrics_url(url)
    if SESSION_TOKEN.fullmatch(token) is None:
        raise ValueError("invalid Cassie REST session token")
    request = Request(url)
    request.add_unredirected_header("Cookie", f"cassie_session={token}")
    with METRICS_OPENER.open(request, timeout=5) as response:
        metrics = json.load(response)["pgwire"]
    observations = metrics["worker_observations"]
    return {
        "messages": metrics["messages_total"],
        "workers": {label: totals["workers"] for label, totals in observations.items()},
        "worker_elapsed_ns": {
            label: {field: totals.get(field) for field in WORKER_ELAPSED_FIELDS}
            for label, totals in observations.items()
        },
        "admission": metrics["query_worker_admission"],
    }


def counter_delta(before: dict, after: dict) -> dict:
    totals = {key: after.get(key, 0) - before.get(key, 0)
              for key in sorted(before.keys() | after.keys())}
    if any(value < 0 for value in totals.values()):
        raise _ObservationValidationError(
            _ValidationCode.COUNTER_REGRESSION, "runtime observation counter went backwards",
        )
    return {key: value for key, value in totals.items() if value}


def worker_elapsed_delta(before: dict, after: dict) -> dict:
    observations = {}
    for label in sorted(before.keys() | after.keys()):
        observed = {}
        for field in WORKER_ELAPSED_FIELDS:
            previous = before.get(label, {}).get(field)
            current = after.get(label, {}).get(field)
            # A new label's counters started at zero. A missing field on a
            # label that was already present does not establish a baseline.
            baseline = 0 if label not in before else previous
            delta = None
            if baseline is not None and current is not None:
                delta = current - baseline
                if delta < 0:
                    raise _ObservationValidationError(
                        _ValidationCode.COUNTER_REGRESSION,
                        f"worker elapsed counter {label}.{field} went backwards",
                    )
            observed[field] = {"before": previous, "after": current, "delta": delta}
        observations[label] = observed
    return observations


def query(connection, protocol: str) -> None:
    from psycopg.pq import ExecStatus

    pq = connection.pgconn
    # Both libpq entry points send the same SQL and request a text result.
    result = pq.exec_(QUERY) if protocol == "simple" else pq.exec_params(QUERY, [])
    if result.status != ExecStatus.TUPLES_OK:
        raise ValueError(f"{protocol} request failed with libpq status {result.status}")
    if (result.ntuples, result.nfields) != (1, 1) or result.get_value(0, 0) != b"1":
        raise ValueError(f"{protocol} request returned an unexpected result")


def client_samples(connection, protocol: str, samples: int, start: Event) -> list[int]:
    start.wait()
    result = []
    for _ in range(samples):
        sent = perf_counter_ns()
        query(connection, protocol)
        result.append(perf_counter_ns() - sent)
    return result


def measure(pool, connections, protocol: str, samples: int, tasks: Path, metrics_url: str,
            metrics_token: str, boundary: dict) -> dict:
    start = Event()
    boundary["phase"] = "metrics_before"
    before_metrics = runtime_metrics(metrics_url, metrics_token)
    boundary["phase"] = "process_before"
    before_switches = thread_switches(tasks)
    boundary["phase"] = "execution"
    try:
        pending = [pool.submit(client_samples, connection, protocol, samples, start)
                   for connection in connections]
        beginning = perf_counter_ns()
        boundary["measurement_start_ns"] = beginning
    finally:
        start.set()
    latencies = [future.result() for future in pending]
    elapsed = perf_counter_ns() - beginning
    boundary["phase"] = "process_after"
    after_switches = thread_switches(tasks)
    boundary["phase"] = "metrics_after"
    after_metrics = runtime_metrics(metrics_url, metrics_token)
    boundary["phase"] = "observation_validation"
    switches = switches_by_thread_name(before_switches, after_switches)
    voluntary, involuntary = switch_totals(switches)
    requests = sum(map(len, latencies))
    messages = counter_delta(before_metrics["messages"], after_metrics["messages"])
    required = ("query",) if protocol == "simple" else ("parse", "bind", "execute", "sync")
    forbidden = ("parse", "bind", "execute", "sync") if protocol == "simple" else ("query",)
    if any(messages.get(label) != requests for label in required) or any(
        messages.get(label, 0) for label in forbidden
    ):
        raise _ObservationValidationError(
            _ValidationCode.FRONTEND_MESSAGE_MISMATCH,
            f"{protocol} message counts disagree with {requests} requests: {messages}",
        )
    return {
        "protocol": protocol,
        "requests": requests,
        "frontend_messages": messages,
        "elapsed_ns": elapsed,
        "client_latencies_ns": latencies,
        "voluntary_switches": voluntary,
        "involuntary_switches": involuntary,
        "server_threads": len(before_switches),
        "switches_by_thread_name": switches,
        "completed_blocking_workers": counter_delta(before_metrics["workers"], after_metrics["workers"]),
        "blocking_worker_elapsed_ns": worker_elapsed_delta(
            before_metrics["worker_elapsed_ns"], after_metrics["worker_elapsed_ns"],
        ),
        "query_worker_admission": counter_delta(before_metrics["admission"], after_metrics["admission"]),
    }


def failure_category(error: Exception) -> str:
    # Exception text can include connection details or request headers.
    if isinstance(error, HTTPError):
        return "metrics_http_error"
    if isinstance(error, URLError):
        return "metrics_connection_error"
    if isinstance(error, OSError):
        return "os_error"
    if isinstance(error, _ObservationValidationError):
        return error.code.value
    if isinstance(error, (ValueError, KeyError)):
        return "invalid_result_or_observation"
    return "driver_error"


def record_arm(output, identity: dict, run) -> bool:
    boundary = {"phase": "setup", "measurement_start_ns": None}
    try:
        evidence = run(boundary)
    except Exception as error:
        row = {**identity, **boundary, "status": "failed", "error": failure_category(error)}
    else:
        row = {**identity, **boundary, **evidence, "status": "passed"}
    output.write(json.dumps(row) + "\n")
    output.flush()
    return row["status"] == "passed"


def positive(text: str) -> int:
    value = int(text)
    if value < 1:
        raise argparse.ArgumentTypeError("expected a positive integer")
    return value


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pid", type=positive, required=True, help="dedicated Linux Cassie PID")
    parser.add_argument("--revision", required=True, help="exact Cassie source or binary identity")
    parser.add_argument("--metrics-url", required=True, help="the same server's HTTP /metrics endpoint")
    parser.add_argument("--clients", type=positive, default=1)
    parser.add_argument("--requests", type=positive, default=200, help="requests per client and arm")
    parser.add_argument("--warmup", type=positive, default=20)
    parser.add_argument("--pairs", type=positive, default=4)
    parser.add_argument("--protocols", nargs=2, choices=PROTOCOLS, default=PROTOCOLS)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if platform.system() != "Linux":
        parser.error("run in the Linux PID namespace of the dedicated server")
    if not (dsn := os.environ.get("CASSIE_DISPATCH_DSN")):
        parser.error("CASSIE_DISPATCH_DSN is required")
    if not (metrics_token := os.environ.get("CASSIE_DISPATCH_METRICS_TOKEN")):
        parser.error("CASSIE_DISPATCH_METRICS_TOKEN is required")
    if SESSION_TOKEN.fullmatch(metrics_token) is None:
        parser.error("invalid Cassie REST session token")
    try:
        validate_metrics_url(args.metrics_url)
    except ValueError as error:
        parser.error(str(error))

    from psycopg import Connection

    tasks = Path(f"/proc/{args.pid}/task")
    with ExitStack() as stack:
        output = stack.enter_context(args.output.open("x"))
        connections = []
        pool = stack.enter_context(ThreadPoolExecutor(max_workers=args.clients))

        def run(protocol, boundary):
            if not connections:
                connections.extend(stack.enter_context(Connection.connect(dsn, autocommit=True))
                                   for _ in range(args.clients))
            boundary["phase"] = "warmup"
            warm = Event()
            warm.set()
            list(pool.map(lambda conn: client_samples(conn, protocol, args.warmup, warm),
                          connections))
            return measure(pool, connections, protocol, args.requests, tasks, args.metrics_url,
                           metrics_token, boundary)

        for pair in range(args.pairs):
            protocols = args.protocols if pair % 2 == 0 else tuple(reversed(args.protocols))
            for arm, protocol in enumerate(protocols, start=1):
                identity = {
                    "pair": pair + 1,
                    "arm": arm,
                    "protocol": protocol,
                    "revision": args.revision,
                    "server_pid": args.pid,
                    "host": platform.uname()._asdict(),
                }
                if not record_arm(output, identity, lambda boundary: run(protocol, boundary)):
                    raise SystemExit("diagnostic arm failed; see the JSONL output")


if __name__ == "__main__":
    main()
