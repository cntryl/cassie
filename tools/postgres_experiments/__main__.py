"""Compare application queries on equally limited PostgreSQL and Cassie containers."""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
from decimal import Decimal, InvalidOperation
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
from time import perf_counter_ns

import psycopg

from . import accounting, rbac, sales
from .load import load, use_schema
from .measure import Target, compare, describe_error
from .model import Workload
from .servers import CASSIE_IMAGE, POSTGRES_IMAGE, ContainerLimits, docker_servers

WORKLOADS = {"rbac": rbac, "accounting": accounting, "sales": sales}


def positive(value: str) -> int:
    number = int(value)
    if number < 1:
        raise argparse.ArgumentTypeError("must be positive")
    return number


def nonnegative(value: str) -> int:
    number = int(value)
    if number < 0:
        raise argparse.ArgumentTypeError("must be non-negative")
    return number


def cpu_nanos(value: str) -> int:
    try:
        number = Decimal(value)
    except InvalidOperation as error:
        raise argparse.ArgumentTypeError("must be a decimal CPU count") from error
    if not number.is_finite() or number <= 0:
        raise argparse.ArgumentTypeError("must be positive")
    nanos = number.scaleb(9)
    if nanos != nanos.to_integral_value():
        raise argparse.ArgumentTypeError("use at most nine decimal places")
    return int(nanos)


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cassie-image", default=CASSIE_IMAGE, help="Cassie image tag or digest")
    parser.add_argument("--postgres-image", default=POSTGRES_IMAGE, help="PostgreSQL 18 image tag or digest")
    parser.add_argument("--cpus", type=cpu_nanos, default="2", help="Docker CPU quota for each server (default: 2)")
    parser.add_argument("--memory-mib", type=positive, default=2048, help="Docker memory limit for each server (default: 2048)")
    parser.add_argument("--storage", choices=("local", "memory"), default="local",
                        help="local Docker volumes or ephemeral memory (default: local)")
    parser.add_argument("--workload", action="append", choices=WORKLOADS, help="repeat to select multiple workloads")
    parser.add_argument("--scale", type=positive, default=1)
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--warmups", type=nonnegative, default=3)
    parser.add_argument("--samples", type=positive, default=20)
    parser.add_argument("--verify-only", action="store_true", help="check results without warmups or samples")
    parser.add_argument("--variants", action="store_true", help="also compare Cassie graph and columnar variants")
    parser.add_argument("--explain", action="store_true", help="capture EXPLAIN ANALYZE outside the measured samples")
    parser.add_argument("--cassie-query-memory-mib", type=positive, help="override Cassie's default per-query budget")
    parser.add_argument("--output", type=Path, help="write the JSON report to this path instead of stdout")
    args = parser.parse_args()
    if args.verify_only:
        args.samples = 0
        args.warmups = 0
    return args


def variant_control(baseline: dict) -> str | None:
    if baseline.get("status") == "passed":
        return "cassie_heap"
    if baseline.get("engines", {}).get("postgres", {}).get("status") == "verified":
        return "postgres"
    return None


def outcomes(
    workload: Workload,
    args: argparse.Namespace,
    control: psycopg.ClientCursor,
    candidate: psycopg.ClientCursor,
    *,
    control_name: str,
    candidate_name: str,
    baselines: dict[str, dict] | None = None,
    postgres_fallback: psycopg.ClientCursor | None = None,
) -> list[dict]:
    cases = []
    for query in workload.queries:
        comparison_sql = query.graph_sql if candidate_name == "cassie_graph" else query.sql
        if comparison_sql is None:
            continue
        control_cursor, control_label = control, control_name
        if baselines is not None:
            selected = variant_control(baselines.get(query.name, {}))
            if selected is None:
                cases.append({"query": query.name, "status": "blocked", "reason": "no verified relational control"})
                continue
            if selected == "postgres":
                assert postgres_fallback is not None
                control_cursor, control_label = postgres_fallback, selected
        result = compare(
            query,
            (Target(control_label, control_cursor, query.sql), Target(candidate_name, candidate, comparison_sql)),
            warmups=args.warmups, samples=args.samples, explain=args.explain, reverse_first=bool(len(cases) % 2),
        )
        cases.append(result)
        print(f"{workload.name}/{candidate_name}/{query.name}: {result['status']}", file=sys.stderr)
        for engine, evidence in result["engines"].items():
            if evidence["status"] != "verified":
                detail = evidence.get("explain_analyze_error", {}).get("detail")
                print(f"  {engine} {evidence.get('sqlstate') or evidence['status']}: {evidence['message']}", file=sys.stderr)
                if detail:
                    print(f"  {detail}", file=sys.stderr)
    return cases


def relational(
    workload: Workload,
    args: argparse.Namespace,
    postgres: psycopg.ClientCursor,
    cassie: psycopg.ClientCursor,
) -> dict:
    print(f"{workload.name}: loading relational fixtures", file=sys.stderr)
    setup = {"postgres": load(postgres, workload, analyze=True), "cassie": load(cassie, workload)}
    queries = (
        outcomes(workload, args, postgres, cassie, control_name="postgres", candidate_name="cassie")
        if all(item["status"] == "loaded" for item in setup.values()) else []
    )
    return {"workload": workload.name, "variant": "relational", "setup": setup, "queries": queries}


def graph_setup(cassie: psycopg.ClientCursor, workload: Workload) -> dict:
    start = perf_counter_ns()
    for statement in workload.graph_ddl:
        try:
            cassie.execute(statement)
        except psycopg.Error as error:
            return {"status": "error", "sql": statement, **describe_error(error)}
    return {"status": "loaded", "graph_ddl_ms": (perf_counter_ns() - start) / 1_000_000}


def optional_variant(
    workload: Workload,
    args: argparse.Namespace,
    cassie: psycopg.ClientCursor,
    variant: psycopg.ClientCursor,
    postgres: psycopg.ClientCursor,
    relational_run: dict,
) -> dict | None:
    if workload.graph_ddl:
        name, candidate = "graph", cassie
    elif any(table.columnar for table in workload.tables):
        name, candidate = "columnar", variant
    else:
        return None

    baselines = {case["query"]: case for case in relational_run["queries"]}
    controls = {variant_control(case) for case in baselines.values()} - {None}
    run = {"workload": workload.name, "variant": name, "setup": {}, "queries": []}
    if not controls:
        run["setup"][f"cassie_{name}"] = {"status": "blocked", "reason": "no verified relational control"}
        return run

    use_schema(cassie, workload, "relational")
    if "postgres" in controls:
        use_schema(postgres, workload, "relational")
    print(f"{workload.name}: loading {name} variant", file=sys.stderr)
    setup = graph_setup(candidate, workload) if name == "graph" else load(candidate, workload, columnar=True)
    run["setup"][f"cassie_{name}"] = setup
    if setup["status"] == "loaded":
        run["queries"] = outcomes(
            workload, args, cassie, candidate, control_name="cassie_heap", candidate_name=f"cassie_{name}",
            baselines=baselines, postgres_fallback=postgres,
        )
    return run


def server_value(cursor: psycopg.ClientCursor, statement: str) -> str:
    cursor.execute(statement)
    return cursor.fetchone()[0]


def run(args: argparse.Namespace) -> dict:
    workloads = [WORKLOADS[name].build(args.scale, args.seed) for name in dict.fromkeys(args.workload or WORKLOADS)]
    limits = ContainerLimits(cpu_nanos=args.cpus, memory_bytes=args.memory_mib * 1024 * 1024)
    report = {
        "started_at_utc": datetime.now(timezone.utc).isoformat(),
        "host": {"platform": platform.platform(), "logical_cpus": os.cpu_count()},
        "client": {
            "python": platform.python_version(),
            "psycopg": psycopg.__version__,
            "protocol": "simple query, text results over Docker-published loopback ports",
            "timing": "sequential alternating execute + fetchall, one active client",
        },
        "fixture": {
            "seed": args.seed,
            "scale": args.scale,
            "expected_rows": {
                workload.name: {table.name: len(table.rows) for table in workload.tables} for workload in workloads
            },
        },
        "warmups_per_engine": args.warmups,
        "samples_per_engine": args.samples,
        "runs": [],
    }
    print("Starting PostgreSQL and Cassie Docker containers with equal resource limits", file=sys.stderr)
    with docker_servers(
        args.postgres_image, args.cassie_image, limits, args.storage, args.cassie_query_memory_mib, args.variants
    ) as pair:
        report.update(pair.metadata)
        with pair.postgres.cursor() as psql, pair.cassie.cursor() as csql:
            report["servers"]["postgres"].update(
                version=server_value(psql, "SELECT version()"),
                analyze_after_load=True,
                data_directory=server_value(psql, "SHOW data_directory"),
                active_durability={
                    name: server_value(psql, f"SHOW {name}")
                    for name in ("fsync", "synchronous_commit", "full_page_writes")
                },
            )
            report["servers"]["cassie"]["version"] = server_value(csql, "SELECT cassie_version()")
            baselines = [relational(workload, args, psql, csql) for workload in workloads]
            report["runs"].extend(baselines)
            if pair.variant is not None:
                with pair.variant.cursor() as vsql:
                    for workload, baseline in zip(workloads, baselines):
                        variant_run = optional_variant(workload, args, csql, vsql, psql, baseline)
                        if variant_run is not None:
                            report["runs"].append(variant_run)
    report["status"] = (
        "passed" if all(
            entry["queries"]
            and all(case["status"] == "passed" for case in entry["queries"])
            and all(setup["status"] == "loaded" for setup in entry["setup"].values())
            for entry in report["runs"]
        ) else "failed"
    )
    return report


def main() -> int:
    args = arguments()
    try:
        report = run(args)
    except (OSError, RuntimeError, psycopg.Error, subprocess.SubprocessError) as error:
        print(f"Experiment failed: {error}", file=sys.stderr)
        return 1
    output = json.dumps(report, indent=2) + "\n"
    if args.output is None:
        sys.stdout.write(output)
    else:
        args.output.write_text(output, encoding="utf-8")
        print(f"Report saved to {args.output}", file=sys.stderr)
    return int(report["status"] != "passed")


if __name__ == "__main__":
    raise SystemExit(main())
