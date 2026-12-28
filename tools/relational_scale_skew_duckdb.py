"""Run embedded DuckDB in a separate limited container for #1751."""

from __future__ import annotations

from contextlib import closing, contextmanager, suppress
import json
import os
from pathlib import Path
from queue import Empty, Queue
import re
from subprocess import PIPE, Popen, SubprocessError, TimeoutExpired
import sys
from tempfile import TemporaryFile
from threading import Thread

from .parity.docker import Limits, docker

DUCKDB_VERSION = "1.4.4"


def worker_image(image: str, cassie: dict) -> dict:
    if not re.fullmatch(r"(?:[^\s@]+@)?sha256:[0-9a-f]{64}", image):
        raise ValueError("DuckDB image must be pinned to an image ID or repository digest")
    inspected = json.loads(docker("image", "inspect", image))[0]
    if any(inspected[key] != cassie[key] for key in ("Os", "Architecture")):
        raise ValueError("Cassie and DuckDB images must have the same OS and architecture")
    return inspected


class DuckdbTransportError(RuntimeError):
    """The worker cannot report further evidence."""


def remove_container(container: str) -> None:
    try:
        docker("container", "rm", "--force", container, timeout=10)
    except RuntimeError as error:
        detail = str(error).strip()
        missing = f"No such container: {container}"
        if detail != missing and not (
            "\n" not in detail and detail.endswith(": " + missing)
        ):
            raise


class DuckdbWorker:
    def __init__(self, process: Popen, container: str, stderr):
        self.process = process
        self.container = container
        self.stderr = stderr
        self.failure: DuckdbTransportError | None = None
        self.responses: Queue = Queue()

        def read_responses():
            try:
                for line in process.stdout:
                    self.responses.put(json.loads(line))
            except (OSError, ValueError) as error:
                self.responses.put(error)
            finally:
                self.responses.put(None)

        Thread(target=read_responses, daemon=True).start()

    def abort(self, message: str) -> DuckdbTransportError:
        # The attach process is only a client. Stop the already-created OCI
        # container by its exact ID even if that client has already exited.
        try:
            remove_container(self.container)
        except (OSError, RuntimeError, SubprocessError) as error:
            message += f"; container cleanup failed: {str(error)[-1000:]}"
        finally:
            if self.process.poll() is None:
                with suppress(ProcessLookupError):
                    self.process.kill()
                self.process.wait()
            self.close_streams()
        fd = self.stderr.fileno()
        size = os.fstat(fd).st_size
        tail = os.pread(fd, 3000, max(0, size - 3000)).decode(errors="replace").strip()
        self.failure = DuckdbTransportError(f"{message}: {tail}" if tail else message)
        return self.failure

    def close_streams(self) -> None:
        for stream in (self.process.stdin, self.process.stdout):
            with suppress(OSError):
                stream.close()

    def close(self) -> None:
        if self.failure is not None:
            return
        try:
            self.process.stdin.close()
            status = self.process.wait(timeout=5)
        except (OSError, TimeoutExpired) as error:
            raise self.abort("DuckDB worker did not exit cleanly") from error
        if status:
            raise self.abort(f"DuckDB worker exited with status {status}")
        self.close_streams()

    def receive(self) -> dict:
        if self.failure is not None:
            raise self.failure
        try:
            response = self.responses.get(timeout=900)
        except Empty as error:
            raise self.abort("DuckDB worker response timed out") from error
        if not isinstance(response, dict):
            raise self.abort("DuckDB worker ended without a valid response")
        return response

    def request(self, **message) -> dict:
        if self.failure is not None:
            raise self.failure
        try:
            self.process.stdin.write(json.dumps(message) + "\n")
            self.process.stdin.flush()
        except OSError as error:
            raise self.abort("could not send request to the DuckDB worker") from error
        return self.receive()


@contextmanager
def container_worker(image: str, limits: Limits):
    memory = str(limits.memory_mib * 1024**2)
    source = Path(__file__).resolve().parents[1]
    with TemporaryFile() as stderr:
        container = docker(
            "container", "create", "--rm", "-i", "--network", "none",
            "--cpus", limits.cpus, "--memory", memory, "--memory-swap", memory,
            "--mount", f"type=bind,source={source},target=/work,readonly",
            "--workdir", "/work", image,
            "python", "-B", "-m", "tools.relational_scale_skew_duckdb",
            str(int(limits.cpus)), str(limits.memory_mib),
        ).strip()
        try:
            process = Popen(
                ["docker", "container", "start", "--attach", "--interactive", container],
                stdin=PIPE, stdout=PIPE, stderr=stderr, text=True, encoding="utf-8",
            )
        except OSError:
            remove_container(container)
            raise
        worker = DuckdbWorker(process, container, stderr)
        try:
            metadata = worker.receive()
            yield worker, verified_metadata(metadata, container, limits)
        finally:
            worker.close()


def verified_metadata(metadata: dict, container: str, limits: Limits) -> dict:
    memory = limits.memory_mib * 1024**2
    if metadata.get("duckdb_version") != DUCKDB_VERSION:
        raise RuntimeError(f"worker requires DuckDB {DUCKDB_VERSION}")
    if metadata.get("settings", {}).get("threads") != int(limits.cpus):
        raise RuntimeError("DuckDB did not apply the declared thread count")
    config = json.loads(docker("container", "inspect", container))[0]["HostConfig"]
    effective_limits = {
        "nano_cpus": config["NanoCpus"],
        "memory_bytes": config["Memory"],
        "memory_swap_bytes": config["MemorySwap"],
    }
    if effective_limits != {
        "nano_cpus": int(limits.cpus) * 10**9,
        "memory_bytes": memory,
        "memory_swap_bytes": memory,
    }:
        raise RuntimeError(f"DuckDB resource limits differ from Cassie: {effective_limits}")
    return {**metadata, "limits": effective_limits}

def main() -> None:
    import duckdb

    from .relational_scale_skew_analytical import serve_duckdb

    cpus, memory_mib = map(int, sys.argv[1:])
    settings = {"threads": cpus, "memory_limit": f"{memory_mib}MiB"}

    def connect():
        return closing(duckdb.connect(config=settings))

    with connect() as connection:
        threads, memory = connection.execute(
            "SELECT current_setting('threads'), current_setting('memory_limit')"
        ).fetchone()
    print(json.dumps({
        "duckdb_version": duckdb.__version__,
        "python_version": sys.version.split()[0],
        "settings": {"threads": threads, "memory_limit": memory},
    }), flush=True)
    serve_duckdb(sys.stdin, sys.stdout, connect, duckdb.Error)


if __name__ == "__main__":
    main()
