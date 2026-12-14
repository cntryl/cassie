"""Check raw sample integrity and recompute per-query paired comparison results."""
from __future__ import annotations

import argparse
from dataclasses import asdict
from hashlib import sha256
import json
from math import ceil, isfinite
from pathlib import Path
from statistics import median

from .qualification import (BUDGET, LIMITS, POSTGRES, add_limit_arguments, container_limits,
                            fixtures, query_budget)

PERCENTILES = ("p50", "p95")


def percentiles(values):
    return {"p50": median(values), "p95": sorted(values)[ceil(0.95 * len(values)) - 1]}


def compare_pair(before, after):
    base, test = percentiles(before), percentiles(after)
    return {"before": base, "after": test, "speedup": {k: base[k] / test[k] for k in PERCENTILES},
            "pass": all(test[k] <= base[k] for k in PERCENTILES),
            "faster": all(test[k] < base[k] for k in PERCENTILES)}


def assess(pairs, envelope=None):
    if len(pairs) != 3:
        raise ValueError("three independent trials required")
    individual = [compare_pair(*p) for p in pairs]
    pooled = compare_pair(*([v for trial in side for v in trial] for side in zip(*pairs)))
    wins = sum(t["pass"] for t in individual)
    result = {
        "trials": individual, "pooled": pooled, "pooled_pass": pooled["pass"], "wins": wins,
        "meets_reference": pooled["pass"] and wins >= 2,
        "repeatable_gain": pooled["faster"] and sum(t["faster"] for t in individual) >= 2,
        "symmetric_max": {k: max(max(t["speedup"][k], 1 / t["speedup"][k])
                                 for t in individual) for k in PERCENTILES},
    }
    if envelope:
        result["aa_envelope"] = envelope
        result["investigate"] = [
            k for k in PERCENTILES if 1 / pooled["speedup"][k] > envelope[k]
            or sum(1 / t["speedup"][k] > envelope[k] for t in individual) >= 2
        ]
    return result


def read_case(entry, query):
    expected = sha256(json.dumps(query.expected).encode()).hexdigest()
    if entry["expected_sha256"] != expected or entry["expected_rows"] != len(query.expected):
        raise ValueError(f"oracle changed for {query.name}")
    if entry["sql"] != {"before": query.sql, "after": query.sql} or entry["status"] != "passed":
        raise ValueError(f"SQL or comparison failure for {query.name}")
    pair = []
    for label in ("before", "after"):
        engine = entry["engines"][label]
        samples = engine["samples_ms"]
        if (engine["status"] != "verified" or len(samples) != 100
                or any(not isfinite(t) or t <= 0 for t in samples)):
            raise ValueError(f"invalid timing for {query.name}")
        if percentiles(samples) != {"p50": engine["median_ms"], "p95": engine["p95_ms"]}:
            raise ValueError(f"percentiles disagree with raw samples for {query.name}")
        pair.append(samples)
    return pair


def load_trials(prefix, *, diagnostic_focus=(), limits=LIMITS, budget=BUDGET):
    workloads = fixtures()
    fixture_hash = sha256(json.dumps([asdict(w) for w in workloads], sort_keys=True).encode()).hexdigest()
    data = {q.name: [] for w in workloads if not diagnostic_focus or w.name in diagnostic_focus
            for q in w.queries}
    identities = {}
    receipts = {}
    seen = set()
    for trial in (1, 2, 3):
        path = Path(f"{prefix}-{trial}.json")
        raw = path.read_bytes()
        receipts[path.name] = sha256(raw).hexdigest()
        report = json.loads(raw)
        if list(diagnostic_focus) != report.get("diagnostic_focus", []):
            raise ValueError(f"unexpected diagnostic workload selection at {path}")
        status = "diagnostic_passed" if diagnostic_focus else "passed"
        if (report["status"] != status or report["trial"] != trial or report["warmups"] != 5
                or report["pairs"] != 100 or report["fixture_sha256"] != fixture_hash
                or report["scale"] != 1 or report["seed"] != 42):
            raise ValueError(f"wrong profile or incomplete trial at {path}")
        for label in ("before", "after"):
            server = report["servers"][label]
            identity = {k: server.get(k) for k in ("image_id", "image_revision", "source_tree")}
            if identities.setdefault(label, identity) != identity:
                raise ValueError(f"image changed in {path}")
            if server["image_architecture"] != "arm64" or not server["volumes"]:
                raise ValueError(f"incorrect platform or missing disk volume in {path}")
            limits.verified(server["limits"])
            for volume in server.get("volume_ids", []):
                if volume in seen:
                    raise ValueError(f"reused volume in {path}")
                seen.add(volume)
            settings = server["settings"]
            if server["image"] == POSTGRES:
                if server["image_id"] != POSTGRES.split("@")[1] or label != "before":
                    raise ValueError("wrong PostgreSQL reference")
            elif (not identity["image_revision"] or not identity["source_tree"]
                  or settings["CASSIE_EXECUTION_RESULT_CACHE_ENABLED"] != "false"
                  or settings["CASSIE_STORAGE_MODE"] != "local"
                  or server["effective_cgroup_limits"]["query_memory_budget_bytes"] != budget):
                raise ValueError("wrong Cassie settings")
        if len(report["runs"]) != len(workloads):
            raise ValueError("missing workload")
        for run, workload in zip(report["runs"], workloads):
            selected = not diagnostic_focus or workload.name in diagnostic_focus
            if run["workload"] != workload.name or len(run["queries"]) != (len(workload.queries) if selected else 0):
                raise ValueError("wrong workload or query count")
            for label in ("before", "after"):
                setup = run["setup"][label]
                if (setup["status"] != "loaded" or setup["index_order"] != "before_inserts"
                        or setup["rows"] != {t.name: len(t.rows) for t in workload.tables}
                        or setup["columnar_tables"]):
                    raise ValueError("wrong relational fixture")
            if not selected:
                controls = run.get("controls", [])
                if len(controls) != len(workload.queries):
                    raise ValueError("missing untimed control")
                for entry, query in zip(controls, workload.queries):
                    if (entry["query"] != query.name or entry["sql"] != query.sql
                            or any(entry["checks"][label]["status"] != "verified"
                                   for label in ("before", "after"))):
                        raise ValueError("failed untimed control")
                continue
            for index, (entry, query) in enumerate(zip(run["queries"], workload.queries)):
                first = ("before", "after")[(index + trial - 1) % 2]
                if entry["query"] != query.name or entry["first_measured"] != first:
                    raise ValueError("wrong SQL or trial order")
                data[query.name].append(read_case(entry, query))
    return data, identities, receipts


def analyze(prefix, calibration=None, reference=False, limits=LIMITS, budget=BUDGET):
    data, images, receipts = load_trials(prefix, limits=limits, budget=budget)
    limits = {}
    if calibration:
        aa, baselines, aa_hashes = load_trials(calibration, limits=limits, budget=budget)
        if baselines["before"] != baselines["after"] or baselines["before"] != images["before"]:
            raise ValueError("calibration and baseline images must match")
        receipts.update(aa_hashes)
        limits = {name: assess(pairs)["symmetric_max"] for name, pairs in aa.items()}
    if reference and images["before"]["image_id"] != POSTGRES.split("@")[1]:
        raise ValueError("wrong reference")
    results = {name: assess(pairs, limits.get(name)) for name, pairs in data.items()}
    report = {"images": images, "sha256": receipts, "queries": results}
    if reference:
        report["parity"] = len(results) == 14 and all(row["meets_reference"] for row in results.values())
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("prefix")
    parser.add_argument("--calibration")
    parser.add_argument("--reference", action="store_true")
    parser.add_argument("--output", type=Path, required=True)
    add_limit_arguments(parser)
    args = parser.parse_args()
    limits = container_limits(args.cpus, args.memory_mib)
    budget = query_budget(args.query_memory_mib)
    report = analyze(args.prefix, args.calibration, args.reference, limits, budget)
    report["limits"] = {"cpu_nanos": limits.cpu_nanos, "memory_bytes": limits.memory_bytes,
                       "query_memory_budget_bytes": budget}
    args.output.write_text(json.dumps(report, indent=2) + "\n")
    for name, row in report["queries"].items():
        p = row["pooled"]
        print(f"{name:28s} {p['before']['p50']:8.4f}/{p['before']['p95']:8.4f} "
              f"{p['after']['p50']:8.4f}/{p['after']['p95']:8.4f} "
              f"wins {row['wins']} speedup {p['speedup']['p50']:.3f}/{p['speedup']['p95']:.3f}",
              row.get("investigate", ""))
    if args.reference:
        print("parity", report["parity"])


if __name__ == "__main__":
    main()
