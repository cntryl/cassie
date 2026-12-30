"""Compare a plain Cassie candidate and its control on one hosted RBAC runner."""

from __future__ import annotations

from collections.abc import Callable
from contextlib import ExitStack
from dataclasses import asdict
from decimal import Decimal
from hashlib import sha256
import json
import os
from pathlib import Path
import platform
import re
import subprocess

import psycopg

from . import perf, rbac_phases
from .docker import LOOPBACK, Limits, Server, docker, git, start
from .plan_cache_qualification import metrics_reader
from .workloads import rbac
from .workloads.model import Query, Workload

SOURCE_DIRECTORY = Path("target/parity-pair-source")
BUILD_SCRATCH = Path("target/parity-pair-build")
SIDES = ("control", "candidate")


def revisions(control: str, candidate: str) -> dict[str, str]:
    if not all(re.fullmatch(r"[0-9a-f]{40}", revision) for revision in (control, candidate)):
        raise ValueError("RBAC comparison requires two full lowercase commit SHAs")
    if control == candidate:
        raise ValueError("RBAC control and candidate must be distinct commits")
    return dict(zip(SIDES, (control, candidate), strict=True))


def source_identity(source: Path, revision: str) -> dict:
    if git("-C", str(source), "rev-parse", "HEAD") != revision:
        raise RuntimeError("RBAC checkout does not match its requested revision")
    if git("-C", str(source), "status", "--porcelain"):
        raise RuntimeError("RBAC checkout must be clean before building its image")
    return {
        "revision": revision,
        "tree": git("-C", str(source), "rev-parse", "HEAD^{tree}"),
        "sha256": {name: sha256((source / name).read_bytes()).hexdigest()
                   for name in ("Dockerfile", "Cargo.lock", "rust-toolchain.toml")},
    }


def build_image(source: Path, revision: str, output: Path) -> dict:
    image = f"cassie-parity:{revision}"
    with output.open("w", encoding="utf-8") as log:
        subprocess.run([
            "docker", "build", "--progress=plain", "--platform=linux/arm64",
            "--label", f"org.opencontainers.image.revision={revision}",
            "--build-arg", f"CASSIE_BUILD_REVISION={revision}", "-t", image, ".",
        ], cwd=source, check=True, timeout=3600, stdout=log, stderr=subprocess.STDOUT)
    identity = rbac_phases.image_identity(image)
    if (identity["revision"], identity["os"], identity["architecture"], identity["worker_observations"]) != (
        revision, "linux", "arm64", False,
    ):
        raise RuntimeError("RBAC image must be the requested plain ARM64 Cassie revision")
    return identity


def container_identity(server: Server, image: dict, profile: Limits) -> dict:
    if not server.container_id:
        raise RuntimeError("missing RBAC container identity")
    details = json.loads(docker("container", "inspect", server.container_id))[0]
    config = details["HostConfig"]
    memory = profile.memory_mib * 1024**2
    limits = {
        "nano_cpus": config["NanoCpus"], "memory_bytes": config["Memory"],
        "memory_with_swap_bytes": config["MemorySwap"],
        # start verifies this budget against the live Cassie startup log.
        "query_memory_bytes": profile.query_memory_mib * 1024**2,
    }
    if (limits["nano_cpus"], limits["memory_bytes"], limits["memory_with_swap_bytes"]) != (
        int(Decimal(profile.cpus) * 10**9), memory, memory,
    ) or details["Image"] != image["id"]:
        raise RuntimeError("RBAC container did not use its requested image and Docker limits")
    storage = [mount for mount in details["Mounts"]
               if mount["Destination"] == "/data" and mount["Type"] == "volume"]
    if len(storage) != 1 or not storage[0].get("Name"):
        raise RuntimeError("RBAC container needs an isolated data volume")
    ports = details["NetworkSettings"]["Ports"]
    for internal, external in (("5432/tcp", server.port), ("8080/tcp", server.rest_port)):
        if ports.get(internal) != [{"HostIp": LOOPBACK, "HostPort": str(external)}]:
            raise RuntimeError("RBAC server ports must be published only on host loopback")
    return {"id": details["Id"], "name": details["Name"], "image_id": details["Image"],
            "pgwire_port": server.port, "rest_port": server.rest_port,
            "data_volume": storage[0]["Name"], "observed_limits": limits}


def plain_metrics_reader(server: Server) -> Callable[[], dict]:
    read = metrics_reader(server)

    def checked() -> dict:
        observed = read()
        hits = observed.get("execution_result_cache", {}).get("hits")
        if type(hits) is not int or hits != 0:
            raise rbac_phases.CounterFault("missing or nonzero result-cache hit counter")
        if "worker_observations" in observed.get("pgwire", {}):
            raise rbac_phases.CounterFault("unexpected feature-enabled worker observations")
        return observed

    return checked


def run_trial(images: dict, profile: Limits, workload: Workload, selected: tuple[Query, ...], trial: dict) -> None:
    order = trial["engine_order"]
    with ExitStack() as stack:
        trial["stage"] = "start_servers"
        live = {}
        for side in order:
            trial["side"] = side
            image = images[side]
            server = start(stack, "cassie", image["id"], profile, expose_rest=True)
            trial["containers"][side] = container_identity(server, image, profile)
            live[side] = server
        trial.pop("side")
        if any(len({container[key] for container in trial["containers"].values()}) != len(SIDES)
               for key in ("id", "name", "data_volume", "pgwire_port", "rest_port")):
            raise RuntimeError("RBAC control and candidate need separate containers, ports and volumes")

        trial["stage"] = "open_sessions"
        simple = {side: stack.enter_context(stack.enter_context(live[side].connect()).cursor())
                  for side in order}
        prepared = {side: stack.enter_context(stack.enter_context(
            psycopg.connect(live[side].conninfo(), autocommit=True)).cursor()) for side in order}
        trial["stage"] = "load_rbac_fixture"
        for side in order:
            trial["side"] = side
            perf.load(simple[side], workload, analyze=False)
            perf.use_schema(prepared[side], workload)
        trial["stage"] = "metrics_login"
        metrics = {}
        for side in order:
            trial["side"] = side
            metrics[side] = plain_metrics_reader(live[side])
        trial.pop("side")
        trial["stage"] = "measure_batches"
        cursors = {"simple": simple, "prepared": prepared}
        for query in selected:
            for protocol in perf.PROTOCOLS:
                trial["batches"].append(rbac_phases.measure_paired_batch(
                    cursors[protocol], query, protocol, order, metrics, rbac_phases.PAIRS,
                ))
        trial["stage"] = "cleanup"
    trial.pop("stage")
    if len(trial["batches"]) == len(selected) * len(perf.PROTOCOLS) and all(
        batch["status"] == "complete" for batch in trial["batches"]
    ):
        trial["status"] = "complete"


def summarize(trials: list[dict], selected: tuple[Query, ...]) -> dict:
    result = {}
    for query in selected:
        for protocol in perf.PROTOCOLS:
            pooled = [pair["ms"] for trial in trials for batch in trial["batches"]
                      if (batch["query"], batch["protocol"]) == (query.name, protocol)
                      for pair in batch["pairs"]]
            result[f"{query.name}/{protocol}"] = {
                **{side: perf.percentiles([pair[side] for pair in pooled]) for side in SIDES},
                "paired_candidate_minus_control": perf.percentiles(
                    [pair["candidate"] - pair["control"] for pair in pooled]),
            }
    return result


def run(expected: dict[str, str], output: Path, profile: Limits) -> int:
    workload = rbac.build(1, 42)
    selected = rbac_phases.selected_queries(workload)
    report = {
        "mode": "rbac_cassie_pair", "status": "incomplete", "profile": asdict(profile),
        "fixture": {"workload": workload.name, "seed": 42, "scale": 1},
        "queries": [{"name": query.name, "sql": query.sql, "expected_rows": len(query.expected)}
                    for query in selected],
        "requested_revisions": expected, "sources": {}, "images": {}, "trials": [],
        "warmups_per_query_protocol": perf.WARMUPS, "measured_pairs_per_batch": rbac_phases.PAIRS,
        "required_trials": rbac_phases.TRIALS,
        "host": {"system": platform.system(), "release": platform.release(), "machine": platform.machine(),
                 "github_run_id": os.environ.get("GITHUB_RUN_ID"),
                 "github_run_attempt": os.environ.get("GITHUB_RUN_ATTEMPT")},
        "client": {"python": platform.python_version(), "psycopg": psycopg.__version__,
                   "libpq_version": psycopg.pq.version()},
        "counter_scope": "per-container pgwire metrics immediately before and after the warmed batch",
    }
    output.mkdir(parents=True, exist_ok=True)
    path = output / "rbac-cassie-pair.json"

    def write_receipt() -> None:
        temporary = path.with_suffix(".tmp")
        temporary.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        temporary.replace(path)

    report["stage"] = "harness_identity"
    try:
        report["harness"] = {"revision": git("rev-parse", "HEAD"), "tree": git("rev-parse", "HEAD^{tree}")}
        for side, revision in expected.items():
            report.update(stage="source_identity", side=side)
            report["sources"][side] = source_identity(SOURCE_DIRECTORY / side, revision)
        report.pop("side")
        report["stage"] = "check_locked_dependencies"
        locks = {source["sha256"]["Cargo.lock"] for source in report["sources"].values()}
        if len(locks) != 1:
            raise RuntimeError("RBAC control and candidate must use the same locked dependencies")
        BUILD_SCRATCH.mkdir(parents=True, exist_ok=True)
        for side, revision in expected.items():
            report.update(stage="build_image", side=side)
            write_receipt()
            print(f"building plain Cassie {side} at {revision}", flush=True)
            report["images"][side] = build_image(SOURCE_DIRECTORY / side, revision,
                                                 BUILD_SCRATCH / f"{side}-build.log")
        report.pop("side")
        report["stage"] = "measure_trials"
        for number in range(1, rbac_phases.TRIALS + 1):
            trial = {"number": number, "engine_order": SIDES if number % 2 else SIDES[::-1],
                     "containers": {}, "batches": [], "status": "incomplete"}
            report["trials"].append(trial)
            try:
                run_trial(report["images"], profile, workload, selected, trial)
            except Exception as error:
                trial["setup_or_transport_error"] = rbac_phases.error_identity(error)
            write_receipt()
        if all(trial["status"] == "complete" for trial in report["trials"]):
            report["pooled_latency_ms"] = summarize(report["trials"], selected)
            report["status"] = "complete"
            report.pop("stage")
    except Exception as error:
        identity = rbac_phases.error_identity(error)
        if isinstance(error, subprocess.CalledProcessError):
            identity["returncode"] = error.returncode
        report["setup_or_transport_error"] = identity
    write_receipt()
    print(f"same-host Cassie RBAC comparison {report['status']}: {path}", flush=True)
    return 0 if report["status"] == "complete" else 1
