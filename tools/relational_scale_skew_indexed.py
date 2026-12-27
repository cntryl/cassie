"""Check the registered indexed scale/skew pages on Cassie and PostgreSQL 19."""

from __future__ import annotations

import argparse
from contextlib import ExitStack
from dataclasses import asdict
from itertools import islice
import json
from pathlib import Path
import platform
from subprocess import SubprocessError

from psycopg import ClientCursor, Error, sql

from .parity.__main__ import PROFILE, servers
from .parity.columnar import error_details
from .parity.docker import POSTGRES, POSTGRES_VERSION, architecture, build_cassie, docker, git
from .parity.perf import INSERT_BATCH, difference
from .relational_scale_skew import CASES, SCALES, Engine, Fixture, IndexedPage

from .relational_scale_skew_timing import (
    Timing, add_timing_arguments, arm_passed, sample_queries, timing_from_arguments, timing_profile,
)


def load(cursor: ClientCursor, engine: Engine, fixture: Fixture, scale: int) -> dict:
    """Build each scale once and stream the rows using bounded INSERT batches."""
    schema = sql.Identifier(f"scale_indexed_{scale}")
    phase = "schema"
    rows_loaded = 0
    try:
        cursor.execute(sql.SQL("CREATE SCHEMA {}").format(schema))
        cursor.execute(sql.SQL("SET search_path TO {}").format(schema))
        phase = "ddl"
        for table in fixture.tables:
            for statement in table.ddl(engine):
                cursor.execute(statement)
        phase = "insert"
        for table in fixture.tables:
            source = table.rows()
            prefix = sql.SQL("INSERT INTO {} VALUES ").format(sql.Identifier(table.name))
            while batch := tuple(islice(source, INSERT_BATCH)):
                row = sql.SQL("({})").format(sql.SQL(", ").join(
                    sql.Placeholder() for _ in batch[0]
                ))
                cursor.execute(
                    prefix + sql.SQL(", ").join(row for _ in batch),
                    [value for values in batch for value in values],
                )
                rows_loaded += len(batch)
        if engine == "postgres":
            phase = "analyze"
            cursor.execute("ANALYZE")
    except Error as error:
        return {"status": "setup_error", "phase": phase, "rows_loaded": rows_loaded,
                "error": error_details(error)}
    return {"status": "pass", "rows_loaded": rows_loaded}


def answer(cursor: ClientCursor, engine: Engine, fixture: Fixture, timing: Timing | None = None) -> dict:
    query = fixture.query(engine)
    try:
        cursor.execute(query, fixture.parameters)
        rows = cursor.fetchall()
    except Error as error:
        return {"status": "query_error", "error": error_details(error)}

    mismatch = difference(rows, fixture.expected)
    result = {"status": "mismatch" if mismatch else "pass", "rows": rows,
              "rows_returned": len(rows), "difference": mismatch}
    try:
        cursor.execute("EXPLAIN ANALYZE " + query, fixture.parameters)
        result["plan"] = [line for (line,) in cursor.fetchall()]
    except Error as error:
        result["plan_error"] = error_details(error)
    if timing is not None and result["status"] == "pass" and result.get("plan"):
        def fetch():
            cursor.execute(query, fixture.parameters)
            return cursor.fetchall()

        result["timing"] = sample_queries(fetch, fixture.expected, timing, Error)
    return result


def check(cursors: dict[str, ClientCursor], scales: tuple[int, ...], timing: Timing | None = None) -> dict:
    """Use identical schema and input for all nine indexed pages at each scale."""
    cases = [case for case in CASES if isinstance(case, IndexedPage)]
    results = []
    for scale in scales:
        setup = {engine: load(cursor, engine, cases[0].fixture(scale), scale)
                 for engine, cursor in cursors.items()}
        pages = []
        for case in cases:
            fixture = case.fixture(scale)
            arms = {}
            for engine, cursor in cursors.items():
                arms[engine] = (answer(cursor, engine, fixture, timing) if setup[engine]["status"] == "pass"
                                else {"status": "not_run"})
            pages.append({**asdict(case), "sql": fixture.query("postgres"),
                          "parameters": fixture.parameters, "expected": fixture.expected,
                          "rows_expected": len(fixture.expected), "arms": arms})
        results.append({"rows": scale, "setup": setup, "cases": pages})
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
    parser.add_argument("--output", type=Path, default=Path("target/scale-skew-indexed.json"))
    add_timing_arguments(parser)
    args = parser.parse_args()
    timing = timing_from_arguments(parser, args)
    scales = tuple(dict.fromkeys(args.scale)) if args.scale else SCALES
    report = {"profile": asdict(PROFILE), "selected_scales": scales, "host": platform.platform(),
              "postgres_image": POSTGRES, "expected_postgres_version": POSTGRES_VERSION,
              "pass": False}
    if timing is not None:
        report["timing_profile"] = timing_profile(timing, "postgres", asdict(PROFILE))
    try:
        report["revision"] = git("rev-parse", "HEAD")
        image = args.cassie_image or build_cassie()
        details = json.loads(docker("image", "inspect", image))[0]
        labels = details["Config"].get("Labels") or {}
        report.update(cassie_image=image, cassie_image_id=details["Id"],
                      cassie_image_revision=labels.get("org.opencontainers.image.revision"),
                      architecture=details["Architecture"])
        if timing is not None:
            docker("pull", POSTGRES, timeout=600)
            postgres_architecture = architecture(POSTGRES)
            cassie_architecture = details["Architecture"]
            report["timing_profile"]["engine_architectures"] = {
                "cassie": cassie_architecture, "postgres": postgres_architecture,
            }
            if cassie_architecture != postgres_architecture:
                raise RuntimeError("Cassie and PostgreSQL timing images must have the same architecture")
            report["timing_profile"]["matched_engine_boundaries"] = True
        with ExitStack() as stack:
            _, cursors = servers(stack, details["Id"], PROFILE)
            report["postgres_version"] = cursors["postgres"].execute("SELECT version()").fetchone()[0]
            report.update(check(cursors, scales, timing))
    except (Error, OSError, RuntimeError, SubprocessError) as error:
        report.update(setup_error=error_details(error))
        report["pass"] = False

    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2, default=str) + "\n")
    return 0 if report["pass"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
