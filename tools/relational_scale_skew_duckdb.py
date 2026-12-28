"""Run embedded DuckDB in a separate limited container for #1751."""

from __future__ import annotations

from contextlib import ExitStack, closing, contextmanager
import json
from pathlib import Path
from queue import Empty, Queue
import re
import secrets
from subprocess import PIPE, Popen, TimeoutExpired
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


class DuckdbWorker:
    def __init__(self, process: Popen):
        self.process = process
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

    def receive(self) -> dict:
        try:
            response = self.responses.get(timeout=900)
        except Empty as error:
            self.process.kill()
            raise RuntimeError("DuckDB worker response timed out") from error
        if not isinstance(response, dict):
            raise RuntimeError("DuckDB worker ended without a valid response")
        return response

    def request(self, **message) -> dict:
        try:
            self.process.stdin.write(json.dumps(message) + "\n")
            self.process.stdin.flush()
        except OSError as error:
            raise RuntimeError("could not send request to the DuckDB worker") from error
        return self.receive()


@contextmanager
def container_worker(image: str, limits: Limits):
    name = f"cassie-scale-duckdb-{secrets.token_hex(6)}"
    memory = str(limits.memory_mib * 1024**2)
    source = Path(__file__).resolve().parents[1]
    with ExitStack() as stack:
        stderr = stack.enter_context(TemporaryFile(mode="w+t"))
        process = stack.enter_context(Popen(
            [
                "docker", "run", "--rm", "-i", "--name", name, "--network", "none",
                "--cpus", limits.cpus, "--memory", memory, "--memory-swap", memory,
                "--mount", f"type=bind,source={source},target=/work,readonly",
                "--workdir", "/work", image,
                "python", "-B", "-m", "tools.relational_scale_skew_duckdb",
                str(int(limits.cpus)), str(limits.memory_mib),
            ],
            stdin=PIPE, stdout=PIPE, stderr=stderr, text=True, encoding="utf-8",
        ))

        def stop():
            try:
                process.stdin.close()
                process.wait(timeout=5)
            except (OSError, TimeoutExpired):
                process.kill()
                process.wait()
            finally:
                if process.returncode:
                    try:
                        docker("container", "rm", "--force", name)
                    except RuntimeError:
                        pass  # --rm might already have removed the container.

        stack.callback(stop)
        worker = DuckdbWorker(process)
        try:
            metadata = worker.receive()
        except RuntimeError as error:
            if process.poll() is not None:
                stderr.seek(0)
                raise RuntimeError(f"{error}: {stderr.read()[-3000:]}") from error
            raise
        if metadata.get("duckdb_version") != DUCKDB_VERSION:
            raise RuntimeError(f"worker requires DuckDB {DUCKDB_VERSION}")
        if metadata.get("settings", {}).get("threads") != int(limits.cpus):
            raise RuntimeError("DuckDB did not apply the declared thread count")
        config = json.loads(docker("container", "inspect", name))[0]["HostConfig"]
        effective_limits = {
            "nano_cpus": config["NanoCpus"],
            "memory_bytes": config["Memory"],
            "memory_swap_bytes": config["MemorySwap"],
        }
        if effective_limits != {
            "nano_cpus": int(limits.cpus) * 10**9,
            "memory_bytes": int(memory),
            "memory_swap_bytes": int(memory),
        }:
            raise RuntimeError(f"DuckDB resource limits differ from Cassie: {effective_limits}")
        yield worker, {**metadata, "limits": effective_limits}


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
