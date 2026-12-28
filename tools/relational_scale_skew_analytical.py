"""Check registered grouped reports and fanouts on Cassie and DuckDB.

Install DuckDB alongside the parity client's dependencies, then run
python -m tools.relational_scale_skew_analytical --scale 10000.
Supply --duckdb-image with a pinned worker image to also collect scoped
diagnostics inside a separately limited DuckDB container.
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
from tempfile import TemporaryDirectory

from psycopg import Error

from .parity.__main__ import PROFILE
from .parity.columnar import error_details
from .parity.docker import build_cassie, docker, git, start
from .parity.perf import INSERT_BATCH, difference
from .relational_scale_skew import CASES, SCALES, Fanout, Fixture, GroupReport
from .relational_scale_skew_duckdb import DuckdbTransportError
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


def profile_duckdb(connection, fixture: Fixture, duckdb_error: type[Exception]) -> dict:
    with TemporaryDirectory(prefix="cassie-duckdb-profile-") as directory:
        path = Path(directory) / "profile.json"
        try:
            connection.execute("SET profiling_output = '" + str(path).replace("'", "''") + "'")
            connection.execute("PRAGMA enable_profiling = 'json'")
            try:
                rows = connection.execute(fixture.query("duckdb"), fixture.parameters).fetchall()
            finally:
                connection.execute("PRAGMA disable_profiling")
            profile = json.loads(path.read_text())
        except (duckdb_error, OSError, ValueError) as error:
            return {"status": "profile_error", "error": error_details(error)}
    mismatch = difference(rows, fixture.expected)
    required = {"system_peak_buffer_memory": int, "cumulative_rows_scanned": int,
                "children": list}
    fields = profile if isinstance(profile, dict) else {}
    missing = [key for key in required if key not in fields]
    invalid = [
        key for key, expected in required.items()
        if key in fields and (type(fields[key]) is not expected
                              or (expected is int and fields[key] < 0))
    ]
    status = "mismatch" if mismatch else "incomplete" if missing or invalid else "pass"
    return {"status": status, "difference": mismatch, "missing_fields": missing,
            "invalid_fields": invalid,
            "rows_returned": len(rows), "scope": "duckdb_query_profile",
            "actual_workers": None, "candidate_count": None,
            "request_accounted_memory_bytes": None, "raw": profile}


def answer_duckdb(connection, fixture: Fixture, duckdb_error: type[Exception],
                  timing: Timing | None = None, *, profile: bool = False) -> dict:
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
    if profile and result["status"] == "pass":
        result["profile"] = profile_duckdb(connection, fixture, duckdb_error)
    return result


def cassie_work(plan: list[str], expected_rows: int) -> dict:
    fields = dict(field.split("=", 1) for field in " ".join(plan).split() if "=" in field)
    diagnostics = dict(field.split(":", 1) for field in fields.get("diagnostics", "").split(",")
                       if ":" in field)

    def numeric(source: dict, keys: tuple[str, ...]) -> dict:
        return {key: int(value) if (value := source.get(key, "")).isascii() and value.isdigit()
                else None for key in keys}

    statement = numeric(fields, (
        "actual_rows", "statement_peak_accounted_memory_bytes", "observed_source_rows",
        "join_left_rows", "join_right_rows", "join_matched_rows", "join_output_rows",
    ))
    statement.update(numeric(diagnostics, (
        "storage_reads_delta", "candidate_count_delta", "result_count_delta",
    )))
    statement.update({key: fields.get(key) for key in (
        "observed_source_path", "observed_source_storage", "actual_access_path",
        "actual_fallback_reason", "actual_join_strategy", "observed_operator_work",
    )})
    runtime = numeric(fields, (
        "column_vector_workers_delta", "column_vector_batches_delta", "row_documents_delta",
    ))
    runtime.update(numeric(diagnostics, ("parallel_aggregation_workers_delta",)))
    required = ("statement_peak_accounted_memory_bytes", "storage_reads_delta",
                "candidate_count_delta", "result_count_delta")
    complete = (statement["actual_rows"] == expected_rows
                and all(statement[key] is not None for key in required)
                and fields.get("runtime_diagnostics_scope") == "runtime_window")
    return {"status": "pass" if complete else "incomplete", "statement": statement,
            "runtime_window": runtime, "runtime_scope": fields.get("runtime_diagnostics_scope"),
            "operator_counts_scope": fields.get("operator_actual_counts_scope")}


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


def serve_duckdb(requests, responses, connect, duckdb_error: type[Exception]) -> None:
    groups = case_groups()
    with ExitStack() as group_stack:
        connection = None
        scale = None
        cases = None
        for line in requests:
            message = json.loads(line)
            if message["action"] == "load":
                group_stack.close()
                connection = None
                scale = message["scale"]
                cases = groups[message["group"]]
                if scale not in SCALES:
                    raise ValueError("unregistered analytical scale")
                try:
                    connection = group_stack.enter_context(connect())
                except duckdb_error as error:
                    response = {"status": "setup_error", "phase": "connect",
                                "error": error_details(error)}
                else:
                    response = load_duckdb(connection, cases[0].fixture(scale), duckdb_error)
            elif message["action"] == "answer" and connection is not None:
                case = cases[message["case"]]
                timing = Timing(**message["timing"]) if message["timing"] is not None else None
                response = answer_duckdb(connection, case.fixture(scale), duckdb_error,
                                         timing, profile=True)
            else:
                raise ValueError("unrecognized analytical worker request")
            responses.write(json.dumps(response, default=str) + "\n")
            responses.flush()


def check(cassie, connect_duckdb, duckdb_error: type[Exception], scales: tuple[int, ...],
          timing: Timing | None = None, *, worker=None) -> dict:
    """Compare full ordered answers, retaining failures in either arm."""
    groups = case_groups()
    results = []
    worker_error = None
    for scale in scales:
        loads = {}
        pages = []
        for index, (label, cases) in enumerate(groups.items()):
            fixture = cases[0].fixture(scale)
            with ExitStack() as stack:
                # Use a separate namespace for each distinct input on the shared server.
                setup = {"cassie": load_cassie(cassie, "cassie", fixture, scale * len(groups) + index)}
                if worker is None:
                    try:
                        duckdb = stack.enter_context(connect_duckdb())
                    except duckdb_error as error:
                        setup["duckdb"] = {"status": "setup_error", "phase": "connect",
                                           "error": error_details(error)}
                    else:
                        setup["duckdb"] = load_duckdb(duckdb, fixture, duckdb_error)
                else:
                    try:
                        setup["duckdb"] = worker.request(action="load", scale=scale, group=label)
                    except DuckdbTransportError as error:
                        worker_error = error_details(error)
                        setup["duckdb"] = {"status": "setup_error", "phase": "worker",
                                           "error": worker_error}
                loads[label] = setup
                if worker_error is not None:
                    break
                for case_index, case in enumerate(cases):
                    fixture = case.fixture(scale)
                    arms = {name: {"status": "not_run"} for name in setup}
                    if setup["cassie"]["status"] == "pass":
                        arms["cassie"] = answer_cassie(cassie, "cassie", fixture, timing)
                        if worker is not None:
                            arms["cassie"]["work"] = cassie_work(
                                arms["cassie"].get("plan", []), len(fixture.expected)
                            )
                    if setup["duckdb"]["status"] == "pass":
                        if worker is None:
                            arms["duckdb"] = answer_duckdb(duckdb, fixture, duckdb_error, timing)
                        else:
                            try:
                                arms["duckdb"] = worker.request(
                                    action="answer", case=case_index,
                                    timing=asdict(timing) if timing is not None else None,
                                )
                            except DuckdbTransportError as error:
                                worker_error = error_details(error)
                                arms["duckdb"] = {"status": "worker_error", "error": worker_error}
                    pages.append({"input": label, **asdict(case), "sql": fixture.sql,
                                  "parameters": fixture.parameters, "expected": fixture.expected,
                                  "rows_expected": len(fixture.expected), "arms": arms})
                    if worker_error is not None:
                        break
                if worker_error is not None:
                    break
        results.append({"rows": scale, "setup": loads, "cases": pages})
        if worker_error is not None:
            return {"scales": results, "pass": False, "worker_error": worker_error}
    passed = all(
        arm_passed(arm, timing)
        for result in results for page in result["cases"] for arm in page["arms"].values()
    )
    if worker is not None:
        passed = passed and all(
            page["arms"]["cassie"].get("work", {}).get("status") == "pass"
            and page["arms"]["duckdb"].get("profile", {}).get("status") == "pass"
            for result in results for page in result["cases"]
        )
    return {"scales": results, "pass": passed}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cassie-image", help="existing Cassie image; default builds HEAD")
    parser.add_argument("--duckdb-image", help="pinned DuckDB 1.4.4 container image ID or digest")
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
        if not args.duckdb_image:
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
            worker = None
            if args.duckdb_image:
                from .relational_scale_skew_duckdb import container_worker, worker_image

                duckdb_image = worker_image(args.duckdb_image, details)
                worker, metadata = stack.enter_context(container_worker(duckdb_image["Id"], PROFILE))
                report.update(duckdb_image_id=duckdb_image["Id"], duckdb_worker=metadata,
                              duckdb_version=metadata["duckdb_version"])
                if timing is not None:
                    report["timing_profile"].update(
                        engine_boundaries={"cassie": "pgwire container", "duckdb": "embedded container"},
                        matched_resource_limits=True,
                        native_pressure_counters="separate diagnostics with engine-specific scopes",
                    )
            server = start(stack, "cassie", details["Id"], PROFILE)
            cursor = stack.enter_context(stack.enter_context(server.connect()).cursor())
            if worker is None:
                report.update(check(cursor, lambda: closing(duckdb.connect(config=duckdb_settings)),
                                    duckdb.Error, scales, timing))
            else:
                report.update(check(cursor, None, RuntimeError, scales, timing, worker=worker))
    except (Error, ImportError, OSError, RuntimeError, SubprocessError, ValueError) as error:
        report.update(setup_error=error_details(error))
        report["pass"] = False

    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2, default=str) + "\n")
    return 0 if report["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
