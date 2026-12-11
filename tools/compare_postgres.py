#!/usr/bin/env python3
"""Quick directional Cassie/PostgreSQL comparison using identical pgbench scripts.

Build Cassie first, then run:
    python3 tools/compare_postgres.py

Requires Docker and a local release binary at target/release/cassie. The script
starts PostgreSQL 18 with its data directory on tmpfs and Cassie in memory mode,
loads the same deterministic 10k-row fixture, then measures indexed reads,
inserts, and a 4-read/1-insert mixed workload. It is a local gauge, not a
publication-grade benchmark: one run per case, one host, and no durability
comparison (both datasets are ephemeral).
"""

from __future__ import annotations

import argparse
import json
import os
import re
import secrets
import socket
import subprocess
import tempfile
import time
from pathlib import Path

POSTGRES_IMAGE = "postgres:18"
READ_SQL = (
    "SELECT id, score FROM bench_documents WHERE tenant_id = 42 "
    "ORDER BY score DESC LIMIT 20;\n"
)
WRITE_SQL = (
    "\\set id :client_id * 1000000000 + :random(1, 2147483647)\n"
    "INSERT INTO bench_documents VALUES (:id, 42, 123, 'write');\n"
)
MIXED_SQL = (
    "\\set id :client_id * 1000000000 + :random(1, 2147483647)\n"
    + READ_SQL * 4
    + "INSERT INTO bench_documents VALUES (:id, 42, 123, 'write');\n"
)


def command(
    args: list[str],
    *,
    input_text: str | None = None,
    check: bool = True,
    timeout: int = 120,
) -> subprocess.CompletedProcess[str]:
    result = subprocess.run(
        args,
        input=input_text,
        text=True,
        capture_output=True,
        check=False,
        timeout=timeout,
    )
    if check and result.returncode:
        raise RuntimeError(
            f"command failed ({result.returncode}): {' '.join(args)}\n"
            f"{result.stdout}\n{result.stderr}"
        )
    return result


def unused_tcp_port() -> int:
    with socket.socket() as listener:
        listener.bind(("0.0.0.0", 0))
        return int(listener.getsockname()[1])


def fixture_sql(row_count: int) -> str:
    statements = [
        "DROP TABLE IF EXISTS bench_documents;",
        "CREATE TABLE bench_documents ("
        "id BIGINT NOT NULL, tenant_id INTEGER NOT NULL, "
        "score INTEGER NOT NULL, payload TEXT NOT NULL);",
    ]
    for start in range(1, row_count + 1, 500):
        rows = []
        for row_id in range(start, min(start + 500, row_count + 1)):
            tenant_id = row_id % 100
            score = (row_id * 7919) % 100_000
            rows.append(f"({row_id},{tenant_id},{score},'payload-{row_id}')")
        statements.append("INSERT INTO bench_documents VALUES " + ",".join(rows) + ";")
    statements.append(
        "CREATE INDEX bench_documents_tenant_idx ON bench_documents (tenant_id);"
    )
    return "\n".join(statements) + "\n"


def client_command(
    tool: str,
    *,
    database: dict[str, object],
    input_text: str | None = None,
    options: tuple[str, ...] = (),
    timeout: int = 120,
    check: bool = True,
) -> subprocess.CompletedProcess[str]:
    server_container = database.get("container")
    if server_container:
        args = [
            "docker", "exec", "-i", "-e", f"PGPASSWORD={database['password']}",
            str(server_container), tool, "-h", "127.0.0.1", "-p", "5432",
        ]
    else:
        args = [
            "docker", "run", "--rm",
            "--add-host=host.docker.internal:host-gateway",
            "-e", f"PGPASSWORD={database['password']}",
            str(database["image"]), tool, "-h", "host.docker.internal",
            "-p", str(database["port"]),
        ]
    args.extend([
        "-U", str(database["user"]), "-d", "postgres", *options,
    ])
    return command(
        args, input_text=input_text, timeout=timeout, check=check
    )


def wait_ready(name: str, database: dict[str, object]) -> None:
    deadline = time.monotonic() + 60
    last_error = "no connection attempt completed"
    while time.monotonic() < deadline:
        result = client_command(
            "psql",
            database=database,
            input_text="SELECT 1;\n",
            options=("-X", "-w", "-qAt", "-v", "ON_ERROR_STOP=1"),
            timeout=8,
            check=False,
        )
        if result.returncode == 0:
            return
        last_error = result.stderr.strip()
        time.sleep(0.3)
    raise RuntimeError(f"{name} was not ready: {last_error}")


def run_pgbench(
    *,
    database: dict[str, object],
    script: str,
    duration_seconds: int,
    clients: int,
) -> subprocess.CompletedProcess[str]:
    server_container = database.get("container")
    if server_container:
        args = ["docker", "exec", "-i", "-e", f"PGPASSWORD={database['password']}",
                str(server_container), "pgbench", "-h", "127.0.0.1", "-p", "5432"]
    else:
        args = ["docker", "run", "--rm",
                "--add-host=host.docker.internal:host-gateway",
                "-e", f"PGPASSWORD={database['password']}", str(database["image"]),
                "pgbench", "-h", "host.docker.internal", "-p", str(database["port"])]
    args.extend([
        "-U", str(database["user"]), "-d", "postgres", "-n", "-M", "simple",
        "-c", str(clients), "-j", "1", "-T", str(duration_seconds),
        "-P", "5", "-r", "-f", "-",
    ])
    return command(
        args, input_text=script, timeout=duration_seconds + 90, check=False
    )


def psql_load(database: dict[str, object], sql: str) -> None:
    client_command(
        "psql",
        database=database,
        input_text=sql,
        options=("-X", "-w", "-q", "-v", "ON_ERROR_STOP=1"),
    )


def parse_metric(output: str, pattern: str) -> float | None:
    match = re.search(pattern, output)
    return float(match.group(1)) if match else None


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--cassie-binary", type=Path, default=Path("target/release/cassie")
    )
    parser.add_argument("--rows", type=int, default=10_000)
    parser.add_argument("--read-write-seconds", type=int, default=15)
    parser.add_argument("--mixed-seconds", type=int, default=30)
    parser.add_argument("--mixed-clients", type=int, default=4)
    args = parser.parse_args()
    if min(args.rows, args.read_write_seconds, args.mixed_seconds, args.mixed_clients) < 1:
        parser.error("row, duration, and client counts must be positive")
    if not args.cassie_binary.is_file():
        parser.error(
            f"{args.cassie_binary} not found; run cargo build --release --locked --bin cassie"
        )

    postgres_password = secrets.token_urlsafe(24)
    cassie_password = secrets.token_urlsafe(24)
    postgres_name = f"cassie-compare-pg-{secrets.token_hex(4)}"
    cassie_port = unused_tcp_port()
    cassie_process: subprocess.Popen[bytes] | None = None
    cassie_log = tempfile.NamedTemporaryFile(prefix="cassie-compare-", delete=False)
    postgres_started = False
    try:
        command(
            [
                "docker",
                "run",
                "-d",
                "--rm",
                "--name",
                postgres_name,
                "--tmpfs",
                "/var/lib/postgresql:rw,size=2g",
                "-e",
                f"POSTGRES_PASSWORD={postgres_password}",
                POSTGRES_IMAGE,
                "-c",
                "fsync=off",
                "-c",
                "synchronous_commit=off",
                "-c",
                "full_page_writes=off",
            ]
        )
        postgres_started = True
        cassie_env = dict(
            os.environ,
            CASSIE_ROOT_PASSWORD=cassie_password,
            CASSIE_STORAGE_MODE="memory",
            CASSIE_PGWIRE_LISTEN=f"0.0.0.0:{cassie_port}",
            CASSIE_ALLOW_INSECURE_NON_LOOPBACK_LISTEN="1",
            CASSIE_REST_LISTEN="127.0.0.1:0",
            RUST_LOG="error",
        )
        cassie_process = subprocess.Popen(
            [str(args.cassie_binary.resolve())],
            env=cassie_env,
            stdout=cassie_log,
            stderr=subprocess.STDOUT,
        )
        databases: dict[str, dict[str, object]] = {
            "postgres": {
                "container": postgres_name,
                "user": "postgres",
                "password": postgres_password,
            },
            "cassie": {
                "image": POSTGRES_IMAGE,
                "port": cassie_port,
                "user": "root",
                "password": cassie_password,
            },
        }
        wait_ready("PostgreSQL", databases["postgres"])
        wait_ready("Cassie", databases["cassie"])
        print(
            json.dumps(
                {
                    "event": "setup",
                    "cassie_binary": str(args.cassie_binary.resolve()),
                    "postgres_image": POSTGRES_IMAGE,
                    "client": "pgbench from the same PostgreSQL image for both servers",
                    "rows": args.rows,
                    "storage": "Cassie memory mode; PostgreSQL tmpfs",
                    "clients_measured_sequentially": True,
                    "postgres_durability": "disabled on tmpfs with fsync=off",
                    "durability_note": "Both are ephemeral; durability semantics still differ.",
                }
            ),
            flush=True,
        )

        workloads = (
            ("indexed_read", READ_SQL, args.read_write_seconds, 1),
            ("insert_only", WRITE_SQL, args.read_write_seconds, 1),
            ("mixed_4read_1write", MIXED_SQL, args.mixed_seconds, args.mixed_clients),
        )
        for workload, script, duration, clients in workloads:
            order = ("postgres", "cassie") if workload != "insert_only" else ("cassie", "postgres")
            signatures: dict[str, str] = {}
            for database_name in order:
                database = databases[database_name]
                psql_load(database, fixture_sql(args.rows))
                signature = client_command(
                    "psql",
                    database=database,
                    input_text=(
                        "SELECT count(*), sum(id), sum(score) "
                        "FROM bench_documents;\n"
                    ),
                    options=("-X", "-w", "-qAt", "-F", "|"),
                ).stdout.strip()
                signatures[database_name] = signature
                result = run_pgbench(
                    database=database,
                    script=script,
                    duration_seconds=duration,
                    clients=clients,
                )
                output = result.stdout + result.stderr
                record = {
                    "workload": workload,
                    "database": database_name,
                    "duration_seconds": duration,
                    "clients": clients,
                    "initial_fixture_signature": signature,
                    "exit_code": result.returncode,
                    "transactions_per_second": parse_metric(
                        output, r"tps = ([0-9.]+)"
                    ),
                    "average_latency_ms": parse_metric(
                        output, r"latency average = ([0-9.]+) ms"
                    ),
                    "pgbench_output": output.strip(),
                }
                print(json.dumps(record, sort_keys=True), flush=True)
                if result.returncode:
                    raise RuntimeError(f"pgbench failed for {database_name}/{workload}")
            if signatures["cassie"] != signatures["postgres"]:
                raise RuntimeError(f"initial fixture mismatch for {workload}: {signatures}")
    finally:
        if cassie_process is not None:
            cassie_process.terminate()
            try:
                cassie_process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                cassie_process.kill()
                cassie_process.wait()
        cassie_log.close()
        if postgres_started:
            command(["docker", "rm", "-f", postgres_name], check=False, timeout=20)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
