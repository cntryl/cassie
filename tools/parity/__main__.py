"""PostgreSQL parity: Docker-hosted Cassie against the pinned PostgreSQL image.

1. Correctness: the SQL corpus and the 14 workload queries must match.
2. Performance: with 2 vCPU and 4 GiB each, Cassie must match or beat
   PostgreSQL at p50 and p95 for every workload query, sent as text and as a
   prepared statement.
3. Writes: the write cases are timed against PostgreSQL with
   synchronous_commit off and on, and reported. They do not decide parity.

A full parity run exits 0 only when 1 and 2 pass and writes report.json.
"""

from __future__ import annotations

import argparse
from contextlib import ExitStack, contextmanager
from dataclasses import asdict
from datetime import datetime, timezone
import json
from pathlib import Path
from subprocess import SubprocessError
import sys

from psycopg import Error, connect

from . import columnar, corpus, perf, writes
from .docker import POSTGRES, POSTGRES_VERSION, Limits, architecture, build_cassie, docker, git, start
from .write_cases import CASES

# The one baseline: 2 vCPU and 4 GiB per server; Cassie's per-query budget is 256 MiB.
PROFILE = Limits("cpu2-mem4096", "2", 4096, 256)


def log(*parts) -> None:
    print(datetime.now(timezone.utc).strftime("%H:%M:%S"), *parts, flush=True)


def servers(stack: ExitStack, image: str, limits: Limits, order=("postgres", "cassie"), *,
            expose_cassie_rest: bool = False):
    """Start both servers in `order`; return them and an open cursor on each."""
    started = {
        engine: start(stack, engine, POSTGRES if engine == "postgres" else image, limits,
                      **({"expose_rest": True} if expose_cassie_rest and engine == "cassie" else {}))
        for engine in order
    }
    cursors = {engine: stack.enter_context(stack.enter_context(server.connect()).cursor())
               for engine, server in started.items()}
    return started, cursors


def correctness(image: str) -> dict:
    with ExitStack() as stack:
        live, cursors = servers(stack, image, PROFILE)
        log("corpus")
        result = {"corpus": corpus.run(live["postgres"].conninfo(), live["cassie"].conninfo())}
        log("workload answers")
        result["workloads"] = perf.check(cursors)
    result["pass"] = not result["corpus"]["failures"] and not result["workloads"]
    return result


def columnar_correctness(image: str | None, output: Path) -> int:
    output.mkdir(parents=True, exist_ok=True)
    path = output / "columnar-correctness.json"
    report = {"cassie_image": image, "profile": asdict(PROFILE), "pass": False}
    try:
        report["revision"] = git("rev-parse", "HEAD")
        image = image or build_cassie()
        report["cassie_image"] = image
        details = json.loads(docker("image", "inspect", image))[0]
        image_id = details["Id"]
        labels = details["Config"].get("Labels") or {}
        report.update(cassie_image_id=image_id, architecture=details["Architecture"],
                      cassie_image_revision=labels.get("org.opencontainers.image.revision"))
        with ExitStack() as stack:
            server = start(stack, "cassie", image_id, PROFILE)
            with server.connect() as connection, connection.cursor() as cursor:
                report.update(columnar.check(cursor))
    except (Error, OSError, RuntimeError, SubprocessError) as error:
        report.update(setup_error=columnar.error_details(error))
        report["pass"] = False
    path.write_text(json.dumps(report, indent=2) + "\n")
    log("columnar correctness", "PASS" if report["pass"] else "FAIL", path)
    return 0 if report["pass"] else 1


def performance(image: str, trials: int, pairs: int) -> dict:
    runs = []
    for number in range(trials):
        order = ("postgres", "cassie") if number % 2 == 0 else ("cassie", "postgres")
        log("performance", PROFILE.name, "trial", number + 1)
        with ExitStack() as stack:
            live, simple = servers(stack, image, PROFILE, order)
            prepared = {engine: stack.enter_context(
                stack.enter_context(connect(server.conninfo(), autocommit=True)).cursor())
                for engine, server in live.items()}
            runs.append(perf.trial({"simple": simple, "prepared": prepared}, order, pairs))
    result = {}
    for protocol in perf.PROTOCOLS:
        samples = [run[protocol] for run in runs]
        verdict = perf.assess(samples)
        result[f"{PROFILE.name}-{protocol}"] = {
            "queries": verdict, "geomean": perf.geomean(verdict), "samples": samples}
    return result


def write_comparison(image: str, cases, trials: int, pairs: int) -> dict:
    @contextmanager
    def serve(order):
        with ExitStack() as stack:
            live, _ = servers(stack, image, PROFILE, order)
            yield {engine: server.conninfo() for engine, server in live.items()}

    return writes.run(serve, cases, trials, pairs, log)


def table(report: dict) -> None:
    print(f"\n{'profile':22} {'query':28} {'postgres p50/p95':>18} {'cassie p50/p95':>18}  result")
    for profile, data in report["performance"].items():
        for name, row in data["queries"].items():
            pg, ours = row["postgres"], row["cassie"]
            print(f"{profile:22} {name:28} {pg['p50']:8.3f}/{pg['p95']:<8.3f} "
                  f"{ours['p50']:8.3f}/{ours['p95']:<8.3f}  {'PASS' if row['pass'] else 'FAIL'}")
        ratio = perf.geomean(data["queries"])
        print(f"{profile:22} {'geomean cassie/postgres':28} {ratio['p50']:.3f}x p50, {ratio['p95']:.3f}x p95")
    print("\nparity", "PASS" if report["parity"] else "FAIL (quick runs never establish parity)" if report["quick"] else "FAIL")


def main() -> int:
    parser = argparse.ArgumentParser(prog="python -m tools.parity", description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--cassie-image", help="existing Cassie image; default builds HEAD")
    parser.add_argument("--quick", action="store_true",
                        help="one trial and 20 pairs, for iterating; never a parity result")
    parser.add_argument("--output", type=Path, default=Path("target/parity"))
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--writes-only", action="store_true",
                      help="only time the write cases, into writes.json; never a parity result")
    mode.add_argument("--columnar-correctness", action="store_true",
                      help="check heap and columnar answers on Cassie, into columnar-correctness.json")
    mode.add_argument("--rbac-phases", action="store_true",
                      help="collect RBAC pgwire diagnostics into rbac-phases.json; never a parity result")
    mode.add_argument("--rbac-cassie-pair", nargs=2, metavar=("CONTROL_SHA", "CANDIDATE_SHA"),
                      help="compare two hosted Cassie checkouts; never a PostgreSQL parity result")
    parser.add_argument("--write-case", action="append", metavar="NAME", choices=[case.name for case in CASES],
                        help="with --writes-only, run this case only (repeatable): %(choices)s")
    args = parser.parse_args()
    if args.write_case and not args.writes_only:
        parser.error("--write-case needs --writes-only")
    if args.rbac_cassie_pair:
        if args.quick or args.cassie_image:
            parser.error("--rbac-cassie-pair requires exact checkout builds and three trials of 100 pairs")
        from . import rbac_cassie_pair

        try:
            expected = rbac_cassie_pair.revisions(*args.rbac_cassie_pair)
        except ValueError as error:
            parser.error(str(error))
        return rbac_cassie_pair.run(expected, args.output, PROFILE)
    if args.columnar_correctness:
        if args.quick:
            parser.error("--quick configures timing and cannot be combined with --columnar-correctness")
        return columnar_correctness(args.cassie_image, args.output)
    if args.rbac_phases:
        if args.quick:
            parser.error("--rbac-phases requires three trials of 100 pairs")
        from . import rbac_phases

        return rbac_phases.run(args.cassie_image, args.output, PROFILE, servers)
    trials, pairs = (1, 20) if args.quick else (3, 100)

    image = args.cassie_image or build_cassie()
    docker("pull", POSTGRES, timeout=600)
    if architecture(image) != architecture(POSTGRES):
        raise SystemExit("Cassie and PostgreSQL images must have the same architecture")
    args.output.mkdir(parents=True, exist_ok=True)
    path = args.output / ("writes.json" if args.writes_only else "report.json")
    report = {"cassie_image": image, "revision": git("rev-parse", "HEAD"), "postgres_image": POSTGRES,
              "postgres_version": POSTGRES_VERSION,
              "architecture": architecture(image), "quick": args.quick}

    if args.writes_only:
        cases = [case for case in CASES if not args.write_case or case.name in args.write_case]
        report["writes"] = write_comparison(image, cases, trials, pairs)
        path.write_text(json.dumps(report, indent=2) + "\n")
        print(writes.table(report["writes"]))
        log("report", path)
        failed = any(result["problems"] for result in report["writes"].values())
        return 0 if not failed and writes.passes(report["writes"]) else 1

    report["correctness"] = correctness(image)
    path.write_text(json.dumps(report, indent=2) + "\n")
    if not report["correctness"]["pass"]:
        failures = report["correctness"]
        log("correctness FAIL:", len(failures["corpus"]["failures"]), "corpus cells,",
            len(failures["workloads"]), "workload answers; see", path)
        return 1
    log("correctness PASS:", report["correctness"]["corpus"]["cells"], "corpus cells and 14 workload queries")

    report["performance"] = performance(image, trials, pairs)
    passed = all(row["pass"] for data in report["performance"].values() for row in data["queries"].values())
    path.write_text(json.dumps(report, indent=2) + "\n")  # The reads are kept; the verdict waits for the writes.

    report["writes"] = write_comparison(image, CASES, trials, pairs)
    passed = passed and writes.passes(report["writes"])
    report["parity"] = passed and not args.quick
    path.write_text(json.dumps(report, indent=2) + "\n")
    table(report)
    print(writes.table(report["writes"]))
    log("report", path)
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
