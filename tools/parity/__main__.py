"""PostgreSQL parity: Docker-hosted Cassie against Docker-hosted PostgreSQL 18.6.

1. Correctness: the SQL corpus and the 14 workload queries must match.
2. Performance: on each Fargate-sized profile, Cassie must match or beat
   PostgreSQL at p50 and p95 for every workload query.

Exits 0 only when both pass. Writes everything to report.json.
"""

from __future__ import annotations

import argparse
from contextlib import ExitStack
from datetime import datetime, timezone
import json
from pathlib import Path
import sys

from . import corpus, perf
from .docker import POSTGRES, Limits, architecture, build_cassie, docker, git, start

# Cassie caps its per-query budget at 64 MiB in a 512 MiB container.
PROFILES = (
    Limits("cpu0.25-mem512", "0.25", 512, 64),
    Limits("cpu1-mem2048", "1", 2048, 256),
    Limits("cpu2-mem4096", "2", 4096, 256),
)


def log(*parts) -> None:
    print(datetime.now(timezone.utc).strftime("%H:%M:%S"), *parts, flush=True)


def servers(stack: ExitStack, image: str, limits: Limits, order=("postgres", "cassie")):
    """Start both servers in `order`; return them and an open cursor on each."""
    started = {engine: start(stack, engine, POSTGRES if engine == "postgres" else image, limits)
               for engine in order}
    cursors = {engine: stack.enter_context(stack.enter_context(server.connect()).cursor())
               for engine, server in started.items()}
    return started, cursors


def correctness(image: str) -> dict:
    with ExitStack() as stack:
        live, cursors = servers(stack, image, PROFILES[-1])
        log("corpus")
        result = {"corpus": corpus.run(live["postgres"].conninfo(), live["cassie"].conninfo())}
        log("workload answers")
        result["workloads"] = perf.check(cursors)
    result["pass"] = not result["corpus"]["failures"] and not result["workloads"]
    return result


def performance(image: str, profiles: tuple[Limits, ...], trials: int, pairs: int) -> dict:
    result = {}
    for limits in profiles:
        runs = []
        for number in range(trials):
            order = ("postgres", "cassie") if number % 2 == 0 else ("cassie", "postgres")
            log("performance", limits.name, "trial", number + 1)
            with ExitStack() as stack:
                _, cursors = servers(stack, image, limits, order)
                runs.append(perf.trial(cursors, order, pairs))
        result[limits.name] = {"queries": perf.assess(runs), "samples": runs}
    return result


def table(report: dict) -> None:
    print(f"\n{'profile':16} {'query':28} {'postgres p50/p95':>18} {'cassie p50/p95':>18}  result")
    for profile, data in report["performance"].items():
        for name, row in data["queries"].items():
            pg, ours = row["postgres"], row["cassie"]
            print(f"{profile:16} {name:28} {pg['p50']:8.3f}/{pg['p95']:<8.3f} "
                  f"{ours['p50']:8.3f}/{ours['p95']:<8.3f}  {'PASS' if row['pass'] else 'FAIL'}")
    print("\nparity", "PASS" if report["parity"] else "FAIL (quick runs never establish parity)" if report["quick"] else "FAIL")


def main() -> int:
    parser = argparse.ArgumentParser(prog="python -m tools.parity", description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--cassie-image", help="existing Cassie image; default builds HEAD")
    parser.add_argument("--quick", action="store_true",
                        help="one profile, one trial and 20 pairs, for iterating; never a parity result")
    parser.add_argument("--output", type=Path, default=Path("target/parity"))
    args = parser.parse_args()

    image = args.cassie_image or build_cassie()
    docker("pull", POSTGRES, timeout=600)
    if architecture(image) != architecture(POSTGRES):
        raise SystemExit("Cassie and PostgreSQL images must have the same architecture")
    args.output.mkdir(parents=True, exist_ok=True)
    path = args.output / "report.json"
    report = {"cassie_image": image, "revision": git("rev-parse", "HEAD"), "postgres_image": POSTGRES,
              "architecture": architecture(image), "quick": args.quick}

    report["correctness"] = correctness(image)
    path.write_text(json.dumps(report, indent=2) + "\n")
    if not report["correctness"]["pass"]:
        failures = report["correctness"]
        log("correctness FAIL:", len(failures["corpus"]["failures"]), "corpus cells,",
            len(failures["workloads"]), "workload answers; see", path)
        return 1
    log("correctness PASS:", report["correctness"]["corpus"]["cells"], "corpus cells and 14 workload queries")

    profiles = PROFILES[1:2] if args.quick else PROFILES
    report["performance"] = performance(image, profiles, 1 if args.quick else 3, 20 if args.quick else 100)
    passed = all(row["pass"] for data in report["performance"].values() for row in data["queries"].values())
    report["parity"] = passed and not args.quick
    path.write_text(json.dumps(report, indent=2) + "\n")
    table(report)
    log("report", path)
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
