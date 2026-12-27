"""Check registered grouped reports and fanouts on Cassie and DuckDB.

Install DuckDB alongside the parity client's dependencies, then run
python -m tools.relational_scale_skew_analytical --scale 10000.
The separate JSON receipt describes correctness and observed plans.
"""

from __future__ import annotations

import argparse
from contextlib import ExitStack, closing
from dataclasses import asdict
from itertools import islice
import json
from pathlib import Path
import platform
from subprocess import SubprocessError

from psycopg import Error

from .parity.__main__ import PROFILE
from .parity.columnar import error_details
from .parity.docker import build_cassie, docker, git, start
from .parity.perf import INSERT_BATCH, difference
from .relational_scale_skew import CASES, SCALES, Fanout, Fixture, GroupReport
from .relational_scale_skew_indexed import answer as answer_cassie
from .relational_scale_skew_indexed import load as load_cassie

from .relational_scale_skew_timing import (
    Timing, add_timing_arguments, arm_passed, sample_queries, timing_from_arguments, timing_profile,
)


def load_duckdb(connection, fixture: Fixture, duckdb_error: type[Exception]) -> dict:
    """Install the matched input using bounded insert batches and no copied oracle rows."""
    phase = "ddl"
    rows_loaded = 0
    try:
        for table in fixture.tables:
            for statement in table.ddl("duckdb"):
                connection.execute(statement)
        phase = "insert"
        for table in fixture.tables:
            source = table.rows()
            while batch := tuple(islice(source, INSERT_BATCH)):
                row = "(" + ", ".join("?" for _ in batch[0]) + ")"
                values = ", ".join(row for _ in batch)
                connection.execute(
                    f"INSERT INTO {table.name} VALUES {values}",
                    [value for values in batch for value in values],
                )
                rows_loaded += len(batch)
    except duckdb_error as error:
        return {"status": "setup_error", "phase": phase, "rows_loaded": rows_loaded,
                "error": error_details(error)}
    return {"status": "pass", "rows_loaded": rows_loaded}


def answer_duckdb(connection, fixture: Fixture, duckdb_error: type[Exception],
                  timing: Timing | None = None) -> dict:
    query = fixture.query("duckdb")
    try:
        rows = connection.execute(query, fixture.parameters).fetchall()
    except duckdb_error as error:
        return {"status": "query_error", "error": error_details(error)}

    mismatch = difference(rows, fixture.expected)
    result = {"status": "mismatch" if mismatch else "pass", "rows": rows,
              "rows_returned": len(rows), "difference": mismatch}
    try:
        result["plan"] = connection.execute(
            "EXPLAIN ANALYZE " + query, fixture.parameters
        ).fetchall()
    except duckdb_error as error:
        result["plan_error"] = error_details(error)
    if timing is not None and result["status"] == "pass" and result.get("plan"):
        result["timing"] = sample_queries(
            lambda: connection.execute(query, fixture.parameters).fetchall(),
            fixture.expected, timing, duckdb_error,
        )
    return result


def case_groups() -> dict:
    """Group cases that share exactly the same generated input at each scale."""
    groups = {}
    for case in CASES:
        if isinstance(case, GroupReport):
            label = f"report-{case.group_count}"
        elif isinstance(case, Fanout):
            label = f"fanout-{case.hot_orders}"
        else:
            continue
        groups.setdefault(label, []).append(case)
    return groups


def check(cassie, connect_duckdb, duckdb_error: type[Exception], scales: tuple[int, ...],
          timing: Timing | None = None) -> dict:
    """Compare full ordered answers, retaining failures in either arm."""
    groups = case_groups()
    results = []
    for scale in scales:
        loads = {}
        pages = []
        for index, (label, cases) in enumerate(groups.items()):
            fixture = cases[0].fixture(scale)
            with ExitStack() as stack:
                # Use a separate namespace for each distinct input on the shared server.
                setup = {"cassie": load_cassie(cassie, "cassie", fixture, scale * len(groups) + index)}
                try:
                    duckdb = stack.enter_context(connect_duckdb())
                except duckdb_error as error:
                    setup["duckdb"] = {"status": "setup_error", "phase": "connect",
                                       "error": error_details(error)}
                else:
                    setup["duckdb"] = load_duckdb(duckdb, fixture, duckdb_error)
                loads[label] = setup
                for case in cases:
                    fixture = case.fixture(scale)
                    arms = {name: {"status": "not_run"} for name in setup}
                    if setup["cassie"]["status"] == "pass":
                        arms["cassie"] = answer_cassie(cassie, "cassie", fixture, timing)
                    if setup["duckdb"]["status"] == "pass":
                        arms["duckdb"] = answer_duckdb(duckdb, fixture, duckdb_error, timing)
                    pages.append({"input": label, **asdict(case), "sql": fixture.sql,
                                  "parameters": fixture.parameters, "expected": fixture.expected,
                                  "rows_expected": len(fixture.expected), "arms": arms})
        results.append({"rows": scale, "setup": loads, "cases": pages})
    passed = all(
        arm_passed(arm, timing)
        for result in results for page in result["cases"] for arm in page["arms"].values()
    )
    return {"scales": results, "pass": passed}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cassie-image", help="existing Cassie image; default builds HEAD")
    parser.add_argument("--scale", type=int, action="append", choices=SCALES,
                        help="run this registered scale; repeatable, defaults to all")
    parser.add_argument("--output", type=Path, default=Path("target/scale-skew-analytical.json"))
    add_timing_arguments(parser)
    args = parser.parse_args()
    timing = timing_from_arguments(parser, args)
    scales = tuple(dict.fromkeys(args.scale)) if args.scale else SCALES
    duckdb_settings = {"threads": int(PROFILE.cpus), "memory_limit": f"{PROFILE.memory_mib}MiB"}
    report = {"profile": asdict(PROFILE), "selected_scales": scales, "host": platform.platform(),
              "duckdb_settings": duckdb_settings, "pass": False}
    if timing is not None:
        report["timing_profile"] = timing_profile(timing, "duckdb", asdict(PROFILE))
    try:
        import duckdb

        report["duckdb_version"] = duckdb.__version__
        report["revision"] = git("rev-parse", "HEAD")
        image = args.cassie_image or build_cassie()
        details = json.loads(docker("image", "inspect", image))[0]
        labels = details["Config"].get("Labels") or {}
        report.update(cassie_image=image, cassie_image_id=details["Id"],
                      cassie_image_revision=labels.get("org.opencontainers.image.revision"),
                      architecture=details["Architecture"])
        with ExitStack() as stack:
            server = start(stack, "cassie", details["Id"], PROFILE)
            cursor = stack.enter_context(stack.enter_context(server.connect()).cursor())
            report.update(check(cursor, lambda: closing(duckdb.connect(config=duckdb_settings)),
                                duckdb.Error, scales, timing))
    except (Error, ImportError, OSError, RuntimeError, SubprocessError) as error:
        report.update(setup_error=error_details(error))
        report["pass"] = False

    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2, default=str) + "\n")
    return 0 if report["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
