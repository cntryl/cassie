"""Emit the original scale-one application snapshot for the Rust diagnostic."""

from dataclasses import asdict
import json
import sys

from . import accounting, rbac, sales


if __name__ == "__main__":
    workloads = [asdict(module.build(1, 42)) for module in (sales, rbac, accounting)]
    sys.stdout.write(json.dumps(workloads, sort_keys=True))
