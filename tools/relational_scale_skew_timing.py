"""Checked serial query samples shared by the scale/skew drivers."""

from __future__ import annotations

import argparse
from dataclasses import asdict, dataclass
from math import ceil
from time import perf_counter_ns

from .parity.columnar import error_details
from .parity.perf import difference


@dataclass(frozen=True)
class Timing:
    samples: int
    warmups: int


def add_timing_arguments(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--samples", type=int, default=0,
                        help="timed checked SELECTs per case and arm, 0 for correctness only")
    parser.add_argument("--warmups", type=int, default=2,
                        help="untimed checked SELECTs per case and arm before timing")


def timing_from_arguments(parser: argparse.ArgumentParser, args: argparse.Namespace) -> Timing | None:
    if args.samples < 0 or args.warmups < 0:
        parser.error("--samples and --warmups must be nonnegative")
    return Timing(args.samples, args.warmups) if args.samples else None


def timing_profile(timing: Timing, comparison: str, profile: dict) -> dict:
    analytical = comparison == "duckdb"
    return {
        **asdict(timing),
        "workload": "relational_scale_skew_analytical" if analytical else "relational_scale_skew_indexed",
        "execution": "serial SELECT execute and fetchall",
        "engine_boundaries": {"cassie": "pgwire container",
                              comparison: "host process" if analytical else "pgwire container"},
        "container_limits": profile,
        "matched_engine_boundaries": not analytical,
        "native_pressure_counters": "not collected",
        "native_capacity_qualification": False,
    }


def sample_queries(fetch, expected, timing: Timing, query_error: type[Exception]) -> dict:
    latencies = []
    failures = []
    for episode, count in (("warmup", timing.warmups), ("sample", timing.samples)):
        for ordinal in range(1, count + 1):
            started = perf_counter_ns()
            try:
                rows = fetch()
            except query_error as error:
                elapsed = perf_counter_ns() - started
                failures.append({"episode": episode, "ordinal": ordinal,
                                 "elapsed_ns": elapsed, "error": error_details(error)})
                continue
            elapsed = perf_counter_ns() - started
            if mismatch := difference(rows, expected):
                failures.append({"episode": episode, "ordinal": ordinal, "elapsed_ns": elapsed,
                                 "difference": mismatch})
            elif episode == "sample":
                latencies.append(elapsed)
        if episode == "warmup" and failures:
            break
    ordered = sorted(latencies)

    def nearest_rank(percentile: int) -> int | None:
        return ordered[ceil(percentile * len(ordered) / 100) - 1] if ordered else None

    passed = not failures and len(latencies) == timing.samples
    measured_ns = sum(latencies)
    return {
        "status": "pass" if passed else "failed",
        "latencies_ns": latencies,
        "failures": failures,
        "p50_ns": nearest_rank(50),
        "p95_ns": nearest_rank(95),
        "p99_ns": nearest_rank(99),
        "queries_per_second": len(latencies) * 1e9 / measured_ns if passed and measured_ns else None,
    }


def arm_passed(arm: dict, timing: Timing | None) -> bool:
    return bool(
        arm["status"] == "pass" and arm.get("plan")
        and (timing is None or arm.get("timing", {}).get("status") == "pass")
    )
