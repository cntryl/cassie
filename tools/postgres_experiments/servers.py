"""Owned Docker servers, with equal CPU and memory budgets for each engine."""

from __future__ import annotations

from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
from decimal import Decimal
import json
import os
import re
import secrets
import subprocess
from time import monotonic, sleep
from typing import Iterator

from psycopg import ClientCursor, Connection, OperationalError

LOOPBACK = "127.0.0.1"
POSTGRES_IMAGE = "postgres:18.6"
CASSIE_IMAGE = "ghcr.io/cntryl/cassie:main"
PG_STORAGE = "/var/lib/postgresql"
CASSIE_STORAGE = "/data"
PG_TMPFS = f"{PG_STORAGE}:rw,size=2g"
CASSIE_SETTINGS = {
    "CASSIE_STORAGE_PATH": f"{CASSIE_STORAGE}/cassie",
    "CASSIE_EMBEDDINGS_PROVIDER": "disabled",
    "CASSIE_EXECUTION_RESULT_CACHE_ENABLED": "false",
    "CASSIE_QUERY_TIMEOUT_MS": "30000",
    "CASSIE_PGWIRE_LISTEN": "0.0.0.0:5432",
    "CASSIE_REST_LISTEN": "127.0.0.1:0",
    "CASSIE_ALLOW_INSECURE_NON_LOOPBACK_LISTEN": "1",
    "RUST_LOG": "error,cassie::server_resources=info",
    "NO_COLOR": "1",
}


def postgres_settings(storage: str) -> dict[str, str]:
    durability = "on" if storage == "local" else "off"
    return {
        "listen_addresses": "*",
        "fsync": durability,
        "synchronous_commit": durability,
        "full_page_writes": durability,
        "statement_timeout": "30s",
    }


@dataclass(frozen=True)
class ContainerLimits:
    cpu_nanos: int
    memory_bytes: int

    def docker_args(self) -> list[str]:
        cpu_count = Decimal(self.cpu_nanos).scaleb(-9).normalize()
        memory = str(self.memory_bytes)
        return ["--cpus", format(cpu_count, "f"), "--memory", memory, "--memory-swap", memory]

    def verified(self, config: dict) -> dict:
        expected = {"NanoCpus": self.cpu_nanos, "Memory": self.memory_bytes, "MemorySwap": self.memory_bytes}
        actual = {key: config.get(key) for key in expected}
        if actual != expected:
            raise RuntimeError(f"Docker did not apply requested limits {expected}. Actual limits: {actual}")
        return actual


@dataclass(frozen=True)
class Endpoint:
    port: int
    user: str
    password: str

    def connect(self) -> Connection:
        return Connection.connect(
            host=LOOPBACK,
            hostaddr=LOOPBACK,
            port=self.port,
            user=self.user,
            password=self.password,
            dbname="postgres",
            sslmode="disable",
            gssencmode="disable",
            options="",
            connect_timeout=2,
            autocommit=True,
            prepare_threshold=None,
            cursor_factory=ClientCursor,
        )


@dataclass(frozen=True)
class DockerPair:
    postgres: Connection
    cassie: Connection
    variant: Connection | None
    metadata: dict


def docker(
    *args: str, env: dict[str, str] | None = None, timeout: int = 45, check: bool = True
) -> subprocess.CompletedProcess:
    try:
        result = subprocess.run(
            ["docker", *args], env=env, capture_output=True, text=True, timeout=timeout
        )
    except FileNotFoundError as error:
        raise RuntimeError("Docker CLI is required") from error
    if check and result.returncode:
        raise RuntimeError(f"docker {args[0]} {args[1]} failed: {result.stderr.strip()}")
    return result


def engine_info() -> dict:
    raw = json.loads(docker("info", "--format", "{{json .}}").stdout)
    fields = {
        "server_version": "ServerVersion",
        "operating_system": "OperatingSystem",
        "architecture": "Architecture",
        "cpus": "NCPU",
        "memory_bytes": "MemTotal",
        "cgroup_version": "CgroupVersion",
        "swap_limits_supported": "SwapLimit",
        "already_running_containers": "ContainersRunning",
    }
    return {label: raw.get(key) for label, key in fields.items()}


def remove_container(container: str) -> None:
    docker("container", "rm", "--force", "--volumes", container)


def inspect_container(container: str) -> dict:
    return json.loads(docker("container", "inspect", container).stdout)[0]


def metadata(inspected: dict, image: str, limits: ContainerLimits) -> tuple[int, dict]:
    bindings = inspected["NetworkSettings"]["Ports"].get("5432/tcp")
    if not bindings or len(bindings) != 1 or bindings[0]["HostIp"] != LOOPBACK:
        raise RuntimeError("Docker did not publish the PostgreSQL wire port exclusively on IPv4 loopback")
    port = int(bindings[0]["HostPort"])
    image_metadata = json.loads(docker("image", "inspect", inspected["Image"]).stdout)[0]
    labels = image_metadata["Config"].get("Labels") or {}
    return port, {
        "image": image,
        "container_id": inspected["Id"],
        "volume_ids": [m["Name"] for m in inspected["Mounts"] if m["Type"] == "volume"],
        "image_id": inspected["Image"],
        "image_digests": image_metadata.get("RepoDigests", []),
        "image_revision": labels.get("org.opencontainers.image.revision"),
        "image_architecture": image_metadata["Architecture"],
        "limits": limits.verified(inspected["HostConfig"]),
        "volumes": [
            mount["Destination"] for mount in inspected["Mounts"] if mount["Type"] == "volume"
        ],
    }


def effective_cassie_limits(container: str) -> dict:
    logs = docker("container", "logs", container)
    for line in (logs.stdout + logs.stderr).splitlines():
        if "Configured Cassie limits from the detected cgroup" not in line:
            continue
        plain = re.sub(r"\x1b\[[0-9;]*m", "", line)
        fields = ("cgroup_memory_limit_bytes", "effective_cpus", "query_memory_budget_bytes",
                  "shared_query_memory_budget_bytes", "query_workers")
        return {
            field: int(match[1])
            for field in fields
            if (match := re.search(rf"\b{field}=(\d+)\b", plain)) is not None
        }
    return {}


def wait_for_connection(name: str, container: str, endpoint: Endpoint, identity_sql: str) -> Connection:
    deadline = monotonic() + 60
    while monotonic() < deadline and inspect_container(container)["State"]["Running"]:
        try:
            connection = endpoint.connect()
        except OperationalError:
            sleep(0.15)
            continue
        try:
            with connection.cursor() as cursor:
                cursor.execute(identity_sql)
                cursor.fetchone()
            return connection
        except BaseException:
            connection.close()
            raise
    state = inspect_container(container)["State"]
    log = docker("container", "logs", "--tail", "25", container, check=False)
    detail = (log.stdout + log.stderr).replace(endpoint.password, "<redacted>")[-3000:].strip()
    raise RuntimeError(
        f"{name} did not become ready (status={state['Status']}, exit={state['ExitCode']}, "
        f"oom_killed={state['OOMKilled']}): {detail}"
    )


def start(
    stack: ExitStack,
    name: str,
    image: str,
    limits: ContainerLimits,
    settings: dict[str, str],
    *,
    auth_variable: str,
    user: str,
    identity_sql: str,
    container_args: tuple[str, ...] = (),
    server_args: tuple[str, ...] = (),
    volume: str | None = None,
) -> tuple[Connection, Endpoint, dict]:
    password = secrets.token_urlsafe(24)
    volume_args = ("--volume", volume) if volume is not None else ()
    container = docker(
        "container", "create",
        "--name", f"cassie-compare-{name}-{secrets.token_hex(6)}",
        "--label", "cntryl.cassie.experiment=postgres-compare",
        "--publish", f"{LOOPBACK}::5432",
        *limits.docker_args(),
        "--env", auth_variable,
        *(item for key, value in settings.items() for item in ("--env", f"{key}={value}")),
        *container_args, *volume_args,
        "--", image, *server_args,
        env={**os.environ, auth_variable: password}, timeout=300,
    ).stdout.strip()
    stack.callback(remove_container, container)
    docker("container", "start", container)
    port, engine_metadata = metadata(inspect_container(container), image, limits)
    if volume is not None and volume not in engine_metadata["volumes"]:
        raise RuntimeError(f"{name} is missing the expected Docker volume at {volume}")
    endpoint = Endpoint(port, user, password)
    connection = stack.enter_context(wait_for_connection(name, container, endpoint, identity_sql))
    if name == "cassie":
        engine_metadata["effective_cgroup_limits"] = effective_cassie_limits(container)
    return connection, endpoint, engine_metadata


@contextmanager
def docker_servers(
    postgres_image: str,
    cassie_image: str,
    limits: ContainerLimits,
    storage: str,
    cassie_memory_mib: int | None,
    variants: bool,
) -> Iterator[DockerPair]:
    docker_metadata = engine_info()
    pg_settings = postgres_settings(storage)
    cassie_settings = {**CASSIE_SETTINGS, "CASSIE_STORAGE_MODE": storage}
    on_disk = storage == "local"
    if cassie_memory_mib is not None:
        cassie_settings["CASSIE_QUERY_MEMORY_BUDGET_BYTES"] = str(cassie_memory_mib * 1024 * 1024)
    postgres_server_args = tuple(
        item for key, value in pg_settings.items() for item in ("-c", f"{key}={value}")
    )
    with ExitStack() as stack:
        postgres, _, postgres_metadata = start(
            stack, "postgres", postgres_image, limits, {"POSTGRES_INITDB_ARGS": "--locale=C --encoding=UTF8"},
            auth_variable="POSTGRES_PASSWORD", user="postgres", identity_sql="SHOW fsync",
            container_args=() if on_disk else ("--tmpfs", PG_TMPFS),
            server_args=postgres_server_args, volume=PG_STORAGE if on_disk else None,
        )
        cassie, endpoint, cassie_metadata = start(
            stack, "cassie", cassie_image, limits, cassie_settings,
            auth_variable="CASSIE_ROOT_PASSWORD", user="root", identity_sql="SELECT cassie_version()",
            volume=CASSIE_STORAGE if on_disk else None,
        )
        if postgres_metadata["image_architecture"] != cassie_metadata["image_architecture"]:
            raise RuntimeError("PostgreSQL and Cassie images must use the same architecture")
        variant = stack.enter_context(endpoint.connect()) if variants else None
        yield DockerPair(
            postgres, cassie, variant, {"docker": docker_metadata, "storage_profile": storage, "servers": {
                "postgres": {
                    **postgres_metadata, "settings": pg_settings, "storage": PG_STORAGE if on_disk else PG_TMPFS,
                },
                "cassie": {**cassie_metadata, "settings": cassie_settings},
            }}
        )
