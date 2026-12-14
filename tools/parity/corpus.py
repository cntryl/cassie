"""Run the SQL corpus on both servers and compare raw protocol results.

Each cell runs in its listed modes: simple text, or extended protocol with text
or binary results. Status, SQLSTATE, command tag, column descriptors, parameter
types and raw row bytes must all match PostgreSQL.
"""

from __future__ import annotations

from collections import Counter
import json
from pathlib import Path
import uuid

from psycopg import pq

CORPUS = Path(__file__).resolve().parents[2] / "crates/cassie-e2e/tests/corpus/postgresql18"
FILES = ("bootstrap", "returning", "boolean", "scalar-receive")
COPY = {pq.ExecStatus.COPY_IN, pq.ExecStatus.COPY_OUT, pq.ExecStatus.COPY_BOTH}


def cells() -> list[dict]:
    return [cell for name in FILES for cell in json.loads((CORPUS / f"{name}.json").read_text())]


def instantiate(cell: dict) -> dict:
    """Give a cell that uses `{fixture}` its own namespace for each run."""
    statements = [cell["sql"], *cell.get("setup", [])]
    if not any("{fixture}" in statement for statement in statements):
        return cell
    namespace = "p18_" + uuid.uuid4().hex
    return {**cell, "sql": cell["sql"].replace("{fixture}", namespace),
            "setup": [statement.replace("{fixture}", namespace) for statement in cell.get("setup", [])]}


def snapshot(result: pq.PGresult) -> dict:
    if result.status in COPY:
        raise RuntimeError("COPY results are not supported by the corpus runner")
    sqlstate = result.error_field(pq.DiagnosticField.SQLSTATE)
    count = result.nfields
    return {
        "status": int(result.status),
        "sqlstate": sqlstate.decode() if sqlstate else None,
        "command_tag": (result.command_status or b"").decode(),
        "columns": [{"name": result.fname(i).hex(), "oid": result.ftype(i), "typmod": result.fmod(i),
                     "size": result.fsize(i), "format": result.fformat(i)} for i in range(count)],
        "rows": [[None if (value := result.get_value(row, col)) is None else value.hex()
                  for col in range(count)] for row in range(result.ntuples)],
        "parameter_oids": [result.param_type(i) for i in range(result.nparams)],
    }


def query(conn: pq.PGconn, sql: str, mode: str, parameters: list[dict]) -> list[dict]:
    if mode == "simple_text":
        conn.send_query(sql.encode())
        results = []
        while (result := conn.get_result()) is not None:
            results.append(snapshot(result))
        return results
    prepared = snapshot(conn.prepare(b"", sql.encode(), [p["oid"] for p in parameters]))
    if prepared["status"] != pq.ExecStatus.COMMAND_OK:
        return [prepared]
    described = snapshot(conn.describe_prepared(b""))
    if described["status"] != pq.ExecStatus.COMMAND_OK:
        return [described]
    values = [None if p["value"] is None else bytes.fromhex(p["value"]) for p in parameters]
    result = snapshot(conn.exec_prepared(b"", values, [p["format"] for p in parameters],
                                         int(mode == "extended_binary")))
    result["parameter_oids"] = described["parameter_oids"]
    result["prepared_columns"] = described["columns"]
    return [result]


def compare(expected: dict, actual: dict, *, ordered: bool) -> list[str]:
    """Names of the fields that differ; unordered rows compare as bags."""
    fields = ("status", "sqlstate", "command_tag", "columns", "parameter_oids", "prepared_columns")
    differences = [field for field in fields if expected.get(field) != actual.get(field)]
    expected_rows, actual_rows = expected["rows"], actual["rows"]
    if not ordered:
        expected_rows = Counter(map(tuple, expected_rows))
        actual_rows = Counter(map(tuple, actual_rows))
    if expected_rows != actual_rows:
        differences.append("rows")
    return differences


def run_side(conninfo: str, cell: dict, mode: str) -> dict:
    conn = pq.PGconn.connect(conninfo.encode())
    try:
        if conn.status != pq.ConnStatus.OK:
            raise RuntimeError(conn.error_message.decode())
        for statement in cell.get("setup", []):
            setup = query(conn, statement, "simple_text", [])
            if len(setup) != 1 or setup[0]["sqlstate"] is not None:
                return {"setup_failed": statement, "results": setup}
        return {"results": query(conn, cell["sql"], mode, cell.get("parameters", []))}
    finally:
        conn.finish()


def run(postgres: str, cassie: str) -> dict:
    """Run every cell in every mode; return the failures."""
    failures, total = [], 0
    for cell in cells():
        for mode in cell["modes"]:
            total += 1
            prepared = instantiate(cell)
            expected = run_side(postgres, prepared, mode)
            actual = run_side(cassie, prepared, mode)
            if "setup_failed" in expected or "setup_failed" in actual:
                differences = ["setup"]
            elif len(expected["results"]) != len(actual["results"]):
                differences = ["result_count"]
            else:
                differences = [f"{i}:{field}"
                               for i, (left, right) in enumerate(zip(expected["results"], actual["results"]))
                               for field in compare(left, right, ordered=cell["ordered"])]
            if differences:
                failures.append({"id": f"{cell['id']}:{mode}", "differences": differences,
                                 "postgres": expected, "cassie": actual})
    return {"cells": total, "passed": total - len(failures), "failures": failures}
