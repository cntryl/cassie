"""Run the strict PostgreSQL comparison for each Fargate-sized resource profile, one at a time."""
from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
from pathlib import Path
import traceback

from . import qualification, verdict


@dataclass(frozen=True)
class Profile:
    name: str
    cpus: str
    memory_mib: int
    query_memory_mib: int


# Cassie caps the per-query budget below 256 MiB in a 512 MiB container, so the smallest
# profile uses the 64 MiB budget Cassie selects for itself.
PROFILES = (
    Profile("cpu0.25-mem512", "0.25", 512, 64),
    Profile("cpu1-mem2048", "1", 2048, 256),
    Profile("cpu2-mem4096", "2", 4096, 256),
)


def run_profile(profile, control, candidate, out, trials):
    directory = out / profile.name
    directory.mkdir(parents=True, exist_ok=False)
    limits = qualification.container_limits(profile.cpus, profile.memory_mib)
    budget = qualification.query_budget(profile.query_memory_mib)
    prefix = directory / "pg"
    for run in trials:
        qualification.trial(control, candidate, run, prefix.with_name(f"pg-{run}.json"),
                            limits=limits, budget=budget)
    report = verdict.analyze(prefix, reference=control == qualification.POSTGRES,
                             limits=limits, budget=budget)
    report["limits"] = {"cpu_nanos": limits.cpu_nanos, "memory_bytes": limits.memory_bytes,
                        "query_memory_budget_bytes": budget}
    (directory / "parity.json").write_text(json.dumps(report, indent=2) + "\n")
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("control", help="Cassie image or 'postgres' for the pinned reference")
    parser.add_argument("candidate")
    parser.add_argument("output", type=Path, help="Fresh directory for all profiles")
    parser.add_argument("--profile", action="append", choices=[p.name for p in PROFILES])
    args = parser.parse_args()
    control = qualification.POSTGRES if args.control == "postgres" else args.control
    selected = [p for p in PROFILES if not args.profile or p.name in args.profile]
    args.output.mkdir(parents=True, exist_ok=False)
    summary = {}
    for profile in selected:
        print(qualification.timestamp(), "profile", profile.name, flush=True)
        try:
            report = run_profile(profile, control, args.candidate, args.output, (1, 2, 3))
        except Exception as error:  # Retain the failure and continue with the next profile.
            summary[profile.name] = {"status": "failed", "error": repr(error),
                                     "traceback": traceback.format_exc()}
            print(qualification.timestamp(), profile.name, "FAILED", repr(error), flush=True)
            continue
        summary[profile.name] = {"status": "passed", "parity": report.get("parity"),
                                 "queries_meeting_reference": sum(
                                     bool(row.get("meets_reference"))
                                     for row in report["queries"].values())}
        print(qualification.timestamp(), profile.name, summary[profile.name], flush=True)
    (args.output / "matrix.json").write_text(json.dumps(summary, indent=2) + "\n")


if __name__ == "__main__":
    main()
