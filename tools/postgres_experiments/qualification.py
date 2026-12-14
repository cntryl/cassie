"""Run one independent pgwire trial on fresh, resource-matched local volumes."""
from __future__ import annotations

import argparse
from contextlib import ExitStack
from dataclasses import asdict
from datetime import datetime, timezone
from decimal import Decimal, InvalidOperation
from hashlib import sha256
import json
from math import ceil
import os
from pathlib import Path
import platform
import subprocess

import psycopg

from . import accounting, rbac, sales
from .load import load
from .measure import Target, check, compare
from .servers import (CASSIE_SETTINGS, CASSIE_STORAGE, PG_STORAGE, ContainerLimits,
                      engine_info, postgres_settings, start)

POSTGRES = "postgres@sha256:e3d24f6906d0760bf4da0dae872415391ededefad23fd471c47dc53b0ddf3c42"
LIMITS = ContainerLimits(2_000_000_000, 2 * 1024**3)
BUDGET = 256 * 1024**2


def container_limits(cpus="2", memory_mib=2048):
    """Per-server Docker limits; the default is the established 2-CPU, 2-GiB profile."""
    try:
        nanos = Decimal(str(cpus)).scaleb(9)
    except InvalidOperation as error:
        raise argparse.ArgumentTypeError(f"invalid CPU count {cpus!r}") from error
    if not nanos.is_finite() or nanos <= 0 or nanos != nanos.to_integral_value():
        raise argparse.ArgumentTypeError(f"invalid CPU count {cpus!r}")
    if memory_mib <= 0:
        raise argparse.ArgumentTypeError("memory must be positive")
    return ContainerLimits(int(nanos), memory_mib * 1024**2)


def add_limit_arguments(parser):
    parser.add_argument("--cpus", default="2", help="Docker CPU quota for each server (default: 2)")
    parser.add_argument("--memory-mib", type=int, default=2048,
                        help="Docker memory and swap limit for each server (default: 2048)")
    parser.add_argument("--query-memory-mib", type=int, default=BUDGET // 1024**2,
                        help="Cassie per-query memory budget (default: 256)")


def query_budget(mib):
    if mib <= 0:
        raise argparse.ArgumentTypeError("query memory must be positive")
    return mib * 1024**2


def expected_cpus(limits):
    # Rust's available_parallelism rounds a fractional cgroup quota up to at least one CPU.
    return max(1, ceil(limits.cpu_nanos / 1_000_000_000))
MODULES = (sales, rbac, accounting)


def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()


def timestamp():
    return datetime.now(timezone.utc).isoformat()


def statement_metrics(before, after):
    """Only associate the last join with a statement which executed a join."""
    deltas = {}
    for key, current in after.items():
        if not isinstance(current, dict):
            continue
        previous = before.get(key, {})
        deltas[key] = {
            field: value - previous[field]
            for field, value in current.items()
            if type(value) is int and type(previous.get(field)) is int
            and not field.startswith("last_") and value != previous[field]
        }
    if deltas.get("joins", {}).get("executions", 0) > 0:
        deltas["join_strategy"] = after["joins"]["last_strategy"]
    else:
        deltas["join_strategy"] = None
    return deltas


def measure_pair(query, targets, reverse):
    # compare() checks its initial request before warming. Count it as warmup 1.
    result = compare(query, targets, warmups=4, samples=100, explain=False, reverse_first=reverse)
    result["first_measured"] = targets[int(reverse)].name
    return result


def start_engine(stack, image, budget=BUDGET, *, diagnostic=False, limits=LIMITS):
    if image == POSTGRES:
        settings = postgres_settings("local")
        conn, endpoint, meta = start(
            stack, "postgres", image, limits, {"POSTGRES_INITDB_ARGS": "--locale=C --encoding=UTF8"},
            auth_variable="POSTGRES_PASSWORD", user="postgres", identity_sql="SHOW fsync",
            server_args=tuple(arg for name, value in settings.items() for arg in ("-c", f"{name}={value}")),
            volume=PG_STORAGE,
        )
        with conn.cursor() as cursor:
            cursor.execute("SELECT version()")
            meta["version"] = cursor.fetchone()[0]
            if not meta["version"].startswith("PostgreSQL 18.6 "):
                raise ValueError(meta["version"])
            for key in ("fsync", "synchronous_commit", "full_page_writes"):
                cursor.execute(f"SHOW {key}")
                if cursor.fetchone()[0] != "on":
                    raise ValueError(f"{key} disabled")
    else:
        settings = {**CASSIE_SETTINGS, "CASSIE_STORAGE_MODE": "local",
                    "CASSIE_QUERY_MEMORY_BUDGET_BYTES": str(budget)}
        if diagnostic:
            settings["CASSIE_REST_LISTEN"] = "0.0.0.0:8080"
        conn, endpoint, meta = start(
            stack, "cassie", image, limits, settings, auth_variable="CASSIE_ROOT_PASSWORD",
            user="root", identity_sql="SELECT cassie_version()", volume=CASSIE_STORAGE,
            container_args=("--publish", "127.0.0.1::8080") if diagnostic else (),
        )
        actual = meta["effective_cgroup_limits"]
        if (actual["query_memory_budget_bytes"] != budget or actual["effective_cpus"] != expected_cpus(limits)
                or actual["cgroup_memory_limit_bytes"] != limits.memory_bytes
                or settings["CASSIE_EXECUTION_RESULT_CACHE_ENABLED"] != "false"):
            raise ValueError(meta)
        revision = meta["image_revision"]
        if not revision or git("rev-parse", revision) != revision:
            raise ValueError("image requires an exact local source identity")
        meta["source_tree"] = git("rev-parse", f"{revision}^{{tree}}")
    if meta["image_architecture"] != "arm64":
        raise ValueError("wrong architecture")
    meta["settings"] = settings
    return conn, endpoint, meta


def fixtures():
    return [module.build(1, 42) for module in MODULES]


def environment(workloads):
    contents = json.dumps([asdict(w) for w in workloads], sort_keys=True)
    return {
        "started": timestamp(), "docker": engine_info(), "host": platform.platform(),
        "client": {"python": platform.python_version(), "psycopg": psycopg.__version__,
                   "protocol": "simple pgwire execute + fetchall with ClientCursor"},
        "load_average": os.getloadavg(), "harness": git("rev-parse", "HEAD"),
        "harness_tree": git("rev-parse", "HEAD^{tree}"),
        "seed": 42, "scale": 1, "fixture_sha256": sha256(contents.encode()).hexdigest(),
        "servers": {}, "runs": [], "status": "running",
    }


def save(path, report):
    partial = path.with_suffix(".tmp")
    partial.write_text(json.dumps(report, indent=2) + "\n")
    partial.replace(path)


def trial(control, candidate, run, path, *, diagnostic_focus=(), limits=LIMITS, budget=BUDGET):
    if path.exists():
        raise FileExistsError(path)
    if git("status", "--porcelain", "--", "tools/postgres_experiments"):
        raise RuntimeError("commit the harness before qualification")
    workloads = fixtures()
    report = environment(workloads)
    labels = ("before", "after") if run % 2 else ("after", "before")
    images = {"before": control, "after": candidate}
    report.update(trial=run, warmups=5, pairs=100, load_order=labels, limits=asdict(limits),
                  query_memory_budget_bytes=budget)
    if diagnostic_focus:
        report["diagnostic_focus"] = list(diagnostic_focus)
    save(path, report)
    with ExitStack() as stack:
        cursors = {}
        for label in labels:
            conn, _, meta = start_engine(stack, images[label], budget, limits=limits)
            report["servers"][label] = meta
            cursors[label] = stack.enter_context(conn.cursor())
        for workload in workloads:
            current = {"workload": workload.name, "setup": {}, "queries": []}
            report["runs"].append(current)
            for label in labels:
                fixture = load(cursors[label], workload, analyze=images[label] == POSTGRES)
                current["setup"][label] = fixture
                save(path, report)
                if fixture["status"] != "loaded":
                    raise RuntimeError(fixture)
            for index, query in enumerate(workload.queries):
                targets = tuple(Target(name, cursors[name], query.sql) for name in ("before", "after"))
                if diagnostic_focus and workload.name not in diagnostic_focus:
                    # Preserve the same schemas, indexes, fixtures and prior statement shapes.
                    # The unselected workload receives one checked execution without sampling.
                    checks = {t.name: check(t, query.expected, "control")[0] for t in targets}
                    if any(v["status"] != "verified" for v in checks.values()):
                        raise ValueError(checks)
                    current.setdefault("controls", []).append(
                        {"query": query.name, "sql": query.sql, "checks": checks}
                    )
                    save(path, report)
                    continue
                result = measure_pair(query, targets, reverse=bool((index + run - 1) % 2))
                result["load_average"] = os.getloadavg()
                current["queries"].append(result)
                save(path, report)
                if result["status"] != "passed":
                    raise RuntimeError(result)
                print(timestamp(), path.name, query.name, *(f"{key} {value['median_ms']:.4f}/{value['p95_ms']:.4f}"
                      for key, value in result["engines"].items()), flush=True)
    # Older full-suite readers require "passed" and predate diagnostic_focus.
    report.update(status="diagnostic_passed" if diagnostic_focus else "passed", finished=timestamp())
    save(path, report)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("control", help="Cassie image or 'postgres' for the pinned reference")
    parser.add_argument("candidate")
    parser.add_argument("prefix", type=Path)
    parser.add_argument("--trial", type=int, choices=(1, 2, 3), action="append")
    add_limit_arguments(parser)
    args = parser.parse_args()
    limits = container_limits(args.cpus, args.memory_mib)
    budget = query_budget(args.query_memory_mib)
    for run in args.trial or [1, 2, 3]:
        trial(POSTGRES if args.control == "postgres" else args.control, args.candidate,
              run, args.prefix.with_name(f"{args.prefix.name}-{run}.json"), limits=limits,
              budget=budget)


if __name__ == "__main__":
    main()
