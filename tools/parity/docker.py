"""Docker-hosted Cassie and PostgreSQL, each with the same CPU and memory limits."""

from __future__ import annotations

from contextlib import ExitStack
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
from tempfile import NamedTemporaryFile
from time import monotonic, sleep

from psycopg import ClientCursor, Connection, OperationalError

POSTGRES = "postgres@sha256:f8f9045d6c44914ba11f543c384de341695e210d2af440c6b82a409de20a80c6"
POSTGRES_VERSION = "19.0"
USER = "root"  # Same role name on both servers.
LOOPBACK = "127.0.0.1"
WORKER_OBSERVATION_FEATURE = "replay-benchmark-observation"
WORKER_OBSERVATION_LABEL = "io.cntryl.cassie.pgwire-worker-observations"


@dataclass(frozen=True)
class Limits:
    name: str
    cpus: str
    memory_mib: int
    query_memory_mib: int


@dataclass(frozen=True)
class Server:
    engine: str
    port: int
    password: str
    rest_port: int | None = None
    container_id: str | None = None

    def conninfo(self) -> str:
        return (f"host={LOOPBACK} port={self.port} user={USER} password={self.password} "
                "dbname=postgres sslmode=disable gssencmode=disable connect_timeout=2")

    def connect(self) -> Connection:
        return Connection.connect(self.conninfo(), autocommit=True, prepare_threshold=None,
                                  cursor_factory=ClientCursor)


def docker(*args: str, env: dict | None = None, timeout: int = 60) -> str:
    result = subprocess.run(["docker", *args], env=env, capture_output=True, text=True, timeout=timeout)
    if result.returncode:
        raise RuntimeError(f"docker {' '.join(args[:2])} failed: {result.stderr.strip()}")
    return result.stdout


def git(*args: str) -> str:
    return subprocess.check_output(["git", *args], text=True).strip()


def build_cassie(*, observe_pgwire_workers: bool = False) -> str:
    """Build the Cassie image from the clean, checked-out commit."""
    if git("status", "--porcelain"):
        raise RuntimeError("commit or stash changes first; the image must match HEAD")
    revision = git("rev-parse", "HEAD")
    repository = "cassie-parity-observed" if observe_pgwire_workers else "cassie-parity"
    image = f"{repository}:{revision}"
    args = ("--label", f"org.opencontainers.image.revision={revision}", "-t", image)
    if observe_pgwire_workers:
        recipe = Path("Dockerfile").read_text(encoding="utf-8")
        build = "cargo build --release --locked --bin cassie"
        if recipe.count(build) != 1:
            raise RuntimeError("expected one Cassie release build in Dockerfile")
        with NamedTemporaryFile(mode="w", encoding="utf-8") as diagnostic_recipe:
            diagnostic_recipe.write(recipe.replace(build, f"{build} --features {WORKER_OBSERVATION_FEATURE}"))
            diagnostic_recipe.flush()
            docker("build", "--file", diagnostic_recipe.name,
                   "--label", f"{WORKER_OBSERVATION_LABEL}=true", *args, ".", timeout=3600)
    else:
        docker("build", *args, ".", timeout=3600)
    return image


def start(stack: ExitStack, engine: str, image: str, limits: Limits, *,
          expose_rest: bool = False) -> Server:
    """Start one server on a fresh volume and wait until it answers."""
    password = secrets.token_urlsafe(24)
    memory = str(limits.memory_mib * 1024**2)
    publish = ["--publish", f"{LOOPBACK}::5432"]
    if expose_rest:
        if engine != "cassie":
            raise ValueError("only disposable Cassie servers expose REST")
        publish.extend(("--publish", f"{LOOPBACK}::8080"))
    if engine == "postgres":
        auth = "POSTGRES_PASSWORD"
        env = {"POSTGRES_USER": USER, "POSTGRES_INITDB_ARGS": "--locale=C --encoding=UTF8"}
        volume = "/var/lib/postgresql"
        server_args = ["-c", "listen_addresses=*", "-c", "statement_timeout=30s"]
    else:
        auth = "CASSIE_ROOT_PASSWORD"
        env = {
            "CASSIE_STORAGE_MODE": "local",
            "CASSIE_STORAGE_PATH": "/data/cassie",
            "CASSIE_EMBEDDINGS_PROVIDER": "disabled",
            "CASSIE_EXECUTION_RESULT_CACHE_ENABLED": "false",
            "CASSIE_QUERY_TIMEOUT_MS": "30000",
            "CASSIE_QUERY_MEMORY_BUDGET_BYTES": str(limits.query_memory_mib * 1024**2),
            "CASSIE_PGWIRE_LISTEN": "0.0.0.0:5432",
            "CASSIE_REST_LISTEN": "0.0.0.0:8080" if expose_rest else "127.0.0.1:0",
            "CASSIE_ALLOW_INSECURE_NON_LOOPBACK_LISTEN": "1",
            "RUST_LOG": "error,cassie::server_resources=info",
            "NO_COLOR": "1",
        }
        volume = "/data"
        server_args = []
    container = docker(
        "container", "create", "--name", f"cassie-parity-{engine}-{secrets.token_hex(6)}",
        *publish, "--volume", volume,
        "--cpus", limits.cpus, "--memory", memory, "--memory-swap", memory,
        "--env", auth, *(arg for key, value in env.items() for arg in ("--env", f"{key}={value}")),
        image, *server_args,
        env={**os.environ, auth: password}, timeout=600,
    ).strip()
    stack.callback(docker, "container", "rm", "--force", "--volumes", container)
    docker("container", "start", container)
    inspected = json.loads(docker("container", "inspect", container))[0]
    ports = inspected["NetworkSettings"]["Ports"]
    port = int(ports["5432/tcp"][0]["HostPort"])
    rest_port = None
    if expose_rest:
        bindings = ports.get("8080/tcp") or []
        if len(bindings) != 1 or bindings[0].get("HostIp") != LOOPBACK:
            raise RuntimeError("disposable Cassie REST must be published only on host loopback")
        rest_port = int(bindings[0]["HostPort"])
    server = Server(engine, port, password, rest_port, container)
    deadline = monotonic() + 60
    while True:
        try:
            with server.connect() as connection:
                verify(engine, connection, container, limits)
            return server
        except OperationalError:
            if monotonic() > deadline:
                logs = subprocess.run(["docker", "logs", "--tail", "25", container],
                                      capture_output=True, text=True).stderr[-3000:]
                raise RuntimeError(f"{engine} did not become ready: {logs}") from None
            sleep(0.2)


def verify(engine: str, connection: Connection, container: str, limits: Limits) -> None:
    """Fail unless the server is the pinned version with the requested limits."""
    if engine == "postgres":
        version = connection.execute("SELECT version()").fetchone()[0]
        if not version.startswith(f"PostgreSQL {POSTGRES_VERSION} "):
            raise RuntimeError(f"expected PostgreSQL {POSTGRES_VERSION}, got {version}")
        return
    logs = subprocess.run(["docker", "logs", container], capture_output=True, text=True)
    match = re.search(r"query_memory_budget_bytes=(\d+)", re.sub(r"\x1b\[[0-9;]*m", "", logs.stdout + logs.stderr))
    if match is None or int(match[1]) != limits.query_memory_mib * 1024**2:
        raise RuntimeError(f"Cassie did not apply the {limits.query_memory_mib} MiB query budget")


def architecture(image: str) -> str:
    return json.loads(docker("image", "inspect", image))[0]["Architecture"]
