"""Run the shared #1389 dashboard control for #1859, #1860 and #1861."""

from __future__ import annotations

import argparse
from contextlib import ExitStack
from dataclasses import asdict, dataclass
from datetime import datetime
import json
from math import ceil
from pathlib import Path
from subprocess import SubprocessError
from time import perf_counter_ns

from psycopg import Error

from .parity.__main__ import PROFILE, servers
from .parity.columnar import error_details
from .parity.docker import POSTGRES, POSTGRES_VERSION, architecture, build_cassie, docker, git
from .parity.perf import difference, load
from .parity.workloads.model import Table, Workload

STAMP = datetime(2026, 1, 1)
COLUMNS = "id, tenant_id, status, payload, account_id, product_id"
INDEX = (
    "CREATE INDEX dashboard_order_feed ON dashboard_orders "
    "(tenant_id, created_at DESC, id DESC) INCLUDE (payload, account_id, product_id) "
    "WHERE status = 'open'"
)


@dataclass(frozen=True)
class Read:
    statement: str
    parameters: tuple
    expected: tuple


def noise(offset: int) -> tuple:
    opened = offset % 5 == 0
    return (100_000 + offset, 99 if opened else 7, "open" if opened else "closed",
            STAMP.replace(minute=2 if opened else 1, second=offset % 4),
            f"noise-{offset}", offset % 16 + 1, offset % 32 + 1)


def dashboard() -> Workload:
    target = tuple((i, 7, "open", STAMP.replace(second=(i - 1) // 2), f"target-{i}", i, i + 10)
                   for i in range(1, 13))
    orders = target + tuple(noise(i) for i in range(10_000))
    tables = (
        Table("dashboard_orders", "id INTEGER PRIMARY KEY, tenant_id INTEGER NOT NULL, "
              "status TEXT NOT NULL, created_at TIMESTAMP NOT NULL, payload TEXT NOT NULL, "
              "account_id INTEGER NOT NULL, product_id INTEGER NOT NULL", orders, (INDEX,)),
        Table("dashboard_accounts", "id INTEGER PRIMARY KEY, name TEXT NOT NULL",
              tuple((i, f"account-{i}") for i in range(1, 17))),
        Table("dashboard_products", "id INTEGER PRIMARY KEY, label TEXT NOT NULL, price INTEGER NOT NULL",
              tuple((i, f"product-{i}", i * 7) for i in range(1, 33))),
        Table("dashboard_checkpoint", "tenant_id INTEGER PRIMARY KEY, last_event INTEGER NOT NULL",
              ((99, 0),)),
    )
    return Workload("ordered_read_control", tables, ())


def dashboard_case() -> Read:
    return Read(
        "SELECT dashboard_orders.id, dashboard_orders.payload, dashboard_accounts.name, "
        "dashboard_products.label, dashboard_products.price FROM dashboard_orders "
        "JOIN dashboard_accounts ON dashboard_orders.account_id = dashboard_accounts.id "
        "JOIN dashboard_products ON dashboard_orders.product_id = dashboard_products.id "
        "WHERE dashboard_orders.tenant_id = 7 AND dashboard_orders.status = 'open' "
        "ORDER BY dashboard_orders.created_at DESC, dashboard_orders.id DESC LIMIT 10",
        (),
        tuple((i, f"target-{i}", f"account-{i}", f"product-{i + 10}", (i + 10) * 7)
              for i in range(12, 2, -1)),
    )


def project(row: tuple) -> tuple:
    return row[:3] + row[4:]


def key_case(key: int, tenant: int, status: str) -> Read:
    expected = ()
    if 100_000 <= key < 110_000:
        row = noise(key - 100_000)
        if row[1:3] == (tenant, status):
            expected = (project(row),)
    return lookup(key, tenant, status, expected)


def lookup(key: int, tenant: int, status: str, expected: tuple) -> Read:
    return Read(f"SELECT {COLUMNS} FROM dashboard_orders "
                "WHERE tenant_id = %s AND id = %s AND status = %s",
                (tenant, key, status), expected)


def page_case(boundary: int | None = None, *, row_cursor: bool = False) -> Read:
    statement = f"SELECT {COLUMNS} FROM dashboard_orders WHERE tenant_id = 99 AND status = 'open'"
    rows = sorted((noise(i) for i in range(0, 10_000, 5)),
                  key=lambda row: (row[3], row[0]), reverse=True)
    parameters = ()
    if boundary is not None:
        stamp = noise(boundary - 100_000)[3]
        rows = [row for row in rows if (row[3], row[0]) < (stamp, boundary)]
        if row_cursor:
            statement += " AND (created_at, id) < (%s, %s)"
            parameters = (stamp, boundary)
        else:
            statement += " AND (created_at < %s OR (created_at = %s AND id < %s))"
            parameters = (stamp, stamp, boundary)
    return Read(statement + " ORDER BY created_at DESC, id DESC LIMIT 25",
                parameters, tuple(project(row) for row in rows[:25]))


def checkpoint_case(event: int, *, old: bool = False) -> Read:
    key = 200_000 + event
    expected = (event - 1, None, None, None, None, None, None) if old else (
        event, key, 99, "open", f"event-{event}", 1, 1)
    return Read("SELECT c.last_event, o.id, o.tenant_id, o.status, o.payload, o.account_id, o.product_id "
                "FROM dashboard_checkpoint c LEFT JOIN dashboard_orders o "
                "ON c.tenant_id = o.tenant_id AND o.id = %s WHERE c.tenant_id = 99",
                (key,), (expected,))


def observe(cursor, query: Read) -> dict:
    start = perf_counter_ns()
    try:
        cursor.execute(query.statement, query.parameters or None)
        rows = cursor.fetchall()
    except Error as error:
        return {"ns": perf_counter_ns() - start, "difference": "query failed",
                "error": error_details(error)}
    elapsed = perf_counter_ns() - start
    mismatch = difference(rows, query.expected)
    return {"ns": elapsed, "rows": len(rows), "difference": mismatch}


def publish(writer, event: int, before_commit) -> None:
    with writer.connection.transaction():
        writer.execute("INSERT INTO dashboard_orders VALUES (%s, 99, 'open', %s, %s, 1, 1)",
                       (200_000 + event, STAMP, f"event-{event}"))
        writer.execute("UPDATE dashboard_checkpoint SET last_event = %s "
                       "WHERE tenant_id = 99 AND last_event = %s", (event, event - 1))
        before_commit()


def explain(cursor, query: Read) -> dict:
    try:
        cursor.execute("EXPLAIN ANALYZE " + query.statement, query.parameters or None)
        return {"lines": [line for (line,) in cursor.fetchall()]}
    except Error as error:
        return {"error": error_details(error)}


def distribution(samples: list[dict]) -> dict:
    elapsed = sorted(sample["ns"] for sample in samples)
    if not elapsed:
        return {}
    return {f"p{p}_ns": elapsed[ceil(len(elapsed) * p / 100) - 1] for p in (50, 95)}


def trial(live, cursors, samples: int, warmups: int, evidence: dict | None = None) -> dict:
    evidence = {} if evidence is None else evidence
    fixture = dashboard()
    steps = {"key_hit": [], "key_miss": [], "key_tenant": [], "key_status": [],
             "first_page": [], "deep_or": [], "deep_tuple": [], "checkpoint": [],
             "key_after_insert": []}
    controls = {}
    verified = []
    evidence.update(samples=steps, fixed_dashboard=controls, differences=verified)
    for arm, cursor in cursors.items():
        evidence["phase"] = f"load:{arm}"
        load(cursor, fixture, analyze=arm == "postgres")
    control = dashboard_case()
    for arm, cursor in cursors.items():
        controls[arm] = {"answer": observe(cursor, control), "plan": explain(cursor, control)}
        if controls[arm]["answer"]["difference"]:
            verified.append({"arm": arm, "stage": "fixed_dashboard", **controls[arm]["answer"]})
    with ExitStack() as stack:
        writers = {}
        for arm, server in live.items():
            evidence["phase"] = f"writer_connect:{arm}"
            writer = stack.enter_context(stack.enter_context(server.connect()).cursor())
            evidence["phase"] = f"writer_schema:{arm}"
            writer.execute("SET search_path TO ordered_read_control")
            writers[arm] = writer
        pages = {"first_page": page_case(), "deep_or": page_case(100035),
                 "deep_tuple": page_case(100035, row_cursor=True)}
        for event in range(1, warmups + samples + 1):
            key = 109_970 - 5 * (event - 1)
            queries = {
                "key_hit": key_case(key, 99, "open"),
                "key_miss": key_case(220_000 + event, 99, "open"),
                "key_tenant": key_case(key, 7, "open"),
                "key_status": key_case(key, 99, "closed"),
                **pages,
            }
            order = tuple(cursors) if event % 2 else tuple(reversed(cursors))
            pair = {name: {} for name in steps}
            evidence["in_flight"] = {"event": event, "cases": pair}
            for arm in order:
                evidence["phase"] = f"read:{event}:{arm}"
                reader = cursors[arm]
                for name, query in queries.items():
                    pair[name][arm] = observe(reader, query)
                key_after = 200_000 + event
                absent = observe(reader, lookup(key_after, 99, "open", ()))
                if absent["difference"]:
                    verified.append({"arm": arm, "event": event, "stage": "key_before_insert", **absent})
                old = checkpoint_case(event, old=True)
                precommit = []

                def before_commit(reader=reader, old=old, arm=arm, precommit=precommit):
                    checked = observe(reader, old)
                    precommit.append(checked)
                    if checked["difference"]:
                        verified.append({"arm": arm, "event": event, "stage": "before_commit", **checked})

                evidence["phase"] = f"publish:{event}:{arm}"
                publish(writers[arm], event, before_commit)
                pair["checkpoint"][arm] = {**observe(reader, checkpoint_case(event)),
                                           "precheck": precommit[0]}
                inserted = ((key_after, 99, "open", f"event-{event}", 1, 1),)
                pair["key_after_insert"][arm] = {
                    **observe(reader, lookup(key_after, 99, "open", inserted)), "precheck": absent,
                }
            for name, arms in pair.items():
                for arm, result in arms.items():
                    if result["difference"]:
                        verified.append({"arm": arm, "event": event, "stage": name, **result})
                if event > warmups:
                    steps[name].append(arms)
            evidence.pop("in_flight")
    evidence["phase"] = "indexed_plans"
    explain_cases = {**queries, "checkpoint": checkpoint_case(warmups + samples)}
    explain_cases["key_after_insert"] = lookup(200_000 + event, 99, "open",
                                          ((200_000 + event, 99, "open", f"event-{event}", 1, 1),))
    plans = {name: {arm: explain(cursor, query) for arm, cursor in cursors.items()}
             for name, query in explain_cases.items()}
    evidence["plans"] = plans
    scan_plans = {}
    evidence["without_feed_index_plans"] = scan_plans
    for arm, cursor in cursors.items():
        evidence["phase"] = f"without_feed_index:{arm}"
        cursor.execute("DROP INDEX dashboard_order_feed")
        scan_plans[arm] = {name: explain(cursor, query) for name, query in pages.items()}
    evidence["distribution"] = {
        name: {
            arm: distribution([pair[arm] for pair in pairs
                               if all(sample["difference"] is None
                                      and sample.get("precheck", {}).get("difference") is None
                                      for sample in pair.values())])
            for arm in cursors
        } for name, pairs in steps.items()
    }
    evidence["phase"] = "complete"
    return evidence


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cassie-image")
    parser.add_argument("--output", type=Path, default=Path("target/ordered-read-qualification.json"))
    parser.add_argument("--quick", action="store_true", help="run one smoke trial only")
    args = parser.parse_args()
    report = {"revision": git("rev-parse", "HEAD"), "profile": asdict(PROFILE),
              "postgres_image": POSTGRES, "postgres_version": POSTGRES_VERSION,
              "quick": args.quick, "trials": []}
    try:
        image = args.cassie_image or build_cassie()
        image_id = json.loads(docker("image", "inspect", image))[0]["Id"]
        report["cassie_image_id"] = image_id
        if architecture(image_id) != architecture(POSTGRES):
            raise RuntimeError("Cassie and PostgreSQL images must share an architecture")
        for run in range(1 if args.quick else 3):
            order = ("postgres", "cassie") if run % 2 == 0 else ("cassie", "postgres")
            entry = {"phase": "start"}
            report["trials"].append(entry)
            with ExitStack() as stack:
                live, cursors = servers(stack, image_id, PROFILE, order)
                trial(live, cursors, 5 if args.quick else 100, 5, entry)
    except (Error, OSError, RuntimeError, SubprocessError) as error:
        report["error"] = error_details(error)
    good = "error" not in report and all(not entry.get("differences") for entry in report["trials"])
    report["answers_match"] = good
    plan_errors = [
        plan["error"]
        for entry in report["trials"]
        for plan in (
            [item["plan"] for item in entry.get("fixed_dashboard", {}).values()]
            + [item for arms in entry.get("plans", {}).values() for item in arms.values()]
            + [item for cases in entry.get("without_feed_index_plans", {}).values() for item in cases.values()]
        ) if "error" in plan
    ]
    report["plan_errors"] = plan_errors
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2, default=str) + "\n")
    return 0 if good and not plan_errors else 1


if __name__ == "__main__":
    raise SystemExit(main())
