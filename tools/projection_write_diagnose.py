"""Run short projection-write diagnostics or summarize existing worker reports."""

import argparse
import hashlib
import json
import os
import statistics
import subprocess
import sys
import tempfile
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
TARGET = "tier4_projection_write"
EXCHANGES = ("BEGIN", "SET LOCAL", "INSERT", "checkpoint UPDATE", "COMMIT")


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True).strip()


def build():
    command = [
        "cargo", "bench", "--locked", "-p", "cassie-e2e", "--bench", TARGET,
        "--features", "replay-benchmark-observation", "--no-run", "--message-format=json",
    ]
    built = subprocess.run(command, cwd=ROOT, stdout=subprocess.PIPE, text=True)
    executable = None
    for line in built.stdout.splitlines():
        event = json.loads(line)
        if event["reason"] == "compiler-message":
            print(event["message"]["rendered"], end="", file=sys.stderr)
        if (event["reason"] == "compiler-artifact" and event["target"]["name"] == TARGET
                and "bench" in event["target"]["kind"] and event["executable"]):
            executable = event["executable"]
    built.check_returncode()
    if not executable:
        raise ValueError(f"Cargo did not return the {TARGET} executable")
    return Path(executable)


def counter_delta(before, after, key, operation=None):
    if before.keys() - after.keys():
        raise ValueError("a worker disappeared during the exchange")
    values = [
        current[key] - (before[label][key] if label in before else 0)
        for label, current in after.items()
        if operation is None or label == operation
    ]
    if any(value < 0 for value in values):
        raise ValueError(f"worker counter {key} went backwards")
    return sum(values)


def report(path):
    data = json.loads(path.read_text())
    if (data.get("status") != "valid" or data["errors"]
            or not data["worker_observations_enabled"] or not data["instrumented_exchange_timings"]):
        raise ValueError(f"{path} is not a verified worker-observed run")
    count = data["samples"]
    phases = data["exchange_samples_ns"]
    traces = data["worker_observation_samples"]
    if (not count or len(traces) != count or len(phases) != count
            or not all(len(sample) == 5 for sample in phases)
            or not all(len(trace) == 6 for trace in traces)):
        raise ValueError("missing exchange or worker samples")
    if (data["verified_checkpoint"] != data["warmups"] + count
            or data["verified_row_count"] != data["seed_rows"] + data["verified_checkpoint"]):
        raise ValueError("incomplete row or checkpoint verification")
    commits = [(trace[-2], trace[-1]) for trace in traces]
    if any(counter_delta(a, b, "workers") == 0 or
           counter_delta(a, b, "workers_without_observation") for a, b in commits):
        raise ValueError("a COMMIT is missing worker attribution")

    def per_commit(key):
        return statistics.median(counter_delta(a, b, key) for a, b in commits)

    print(f"{data['storage']} | {data['measured_start_rows']} rows before measurement | "
          f"{count} verified transactions")
    phase_times = (statistics.median(int(n) for n in values) / 1e6 for values in zip(*phases))
    print("  Exchange p50 (ms)  " + "  ".join(
        f"{name} {elapsed:.3f}" for name, elapsed in zip(EXCHANGES, phase_times)))
    for phase in (2, 3):
        times = []
        for trace in traces:
            before, after = trace[phase:phase + 2]
            if not counter_delta(before, after, "workers") or counter_delta(
                    before, after, "workers_without_observation"):
                raise ValueError(f"{EXCHANGES[phase]} is missing worker attribution")
        for label, worker in (("bind plan", "pgwire_bind_plan"), ("describe", "pgwire_describe"),
                              ("execute", "pgwire_extended_query")):
            calls = []
            durations = []
            for trace in traces:
                before, after = trace[phase:phase + 2]
                calls.append(counter_delta(before, after, "workers", worker))
                durations.append(counter_delta(before, after, "operation_elapsed_ns", worker))
            if any(calls):
                times.append(f"{label} {statistics.median(calls):g} / {statistics.median(durations)/1e3:.0f}")
            else:
                times.append(f"{label} no observed calls")
        print(f"  {EXCHANGES[phase]} worker p50 (calls / µs)  " + "  ".join(times))
    print(f"  COMMIT worker p50  post-commit {per_commit('post_commit_elapsed_ns')/1e6:.3f} ms"
          f"  native commit calls {per_commit('native_elapsed_ns')/1e6:.3f} ms (overlap)")
    print("  Native attempts per COMMIT (medians)  " + "  ".join(
        f"{label} {per_commit(key):g}" for label, key in (
            ("total", "native_attempts"), ("buffered", "native_buffered_attempts"),
            ("strict", "native_strict_attempts"), ("column", "native_column_attempts"),
            ("hash", "native_hash_attempts"), ("time-series", "native_time_series_attempts"),
            ("outside named scopes", "native_primary_attempts"))))
    engine = []
    for label, key in (("WAL fsyncs", "wal_fsync_count"), ("ledger file syncs", "wal_ledger_file_syncs"),
                       ("ledger directory syncs", "wal_ledger_directory_syncs")):
        delta = data["native_after"][key] - data["native_before"][key]
        if delta < 0:
            raise ValueError(f"engine counter {key} went backwards")
        engine.append(f"{label} {delta}")
    print("  Midge engine totals over measured window  " + "  ".join(engine))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, nargs="+", help="summarize existing benchmark JSON")
    args = parser.parse_args()
    if args.report:
        for path in args.report:
            report(path)
        return

    revision = git("rev-parse", "HEAD")
    if git("status", "--porcelain"):
        revision += "-dirty"
    binary = build()
    digest = hashlib.sha256()
    with binary.open("rb") as handle:
        for block in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(block)
    target = ROOT / "target" / "projection-write"
    target.mkdir(parents=True, exist_ok=True)
    output = Path(tempfile.mkdtemp(prefix="diagnosis-", dir=target))
    print(f"Raw reports in {output}", flush=True)
    base = {key: value for key, value in os.environ.items() if not key.startswith("CASSIE_")}
    for storage in ("memory", "local"):
        for seed in (0, 512):
            path = output / f"{storage}-{seed}.json"
            with tempfile.TemporaryDirectory(prefix="cassie-write-") as temp:
                env = {
                    **base, "TMPDIR": temp, "CASSIE_PROJECTION_BENCH_STORAGE": storage,
                    "CASSIE_PROJECTION_BENCH_SEED": str(seed), "CASSIE_PROJECTION_BENCH_WARMUPS": "2",
                    "CASSIE_PROJECTION_BENCH_SAMPLES": "5", "CASSIE_PROJECTION_BENCH_INSTRUMENT": "yes",
                    "CASSIE_PROJECTION_BENCH_WORKER_OBSERVATIONS": "yes",
                    "CASSIE_PROJECTION_BENCH_SOURCE": f"{revision} sha256={digest.hexdigest()}",
                }
                with path.open("w") as sink:
                    subprocess.run([str(binary)], cwd=ROOT, env=env, stdout=sink, check=True)
            report(path)


if __name__ == "__main__":
    main()
