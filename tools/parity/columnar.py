"""Check analytical workload answers on Cassie's heap and columnar layouts."""

from __future__ import annotations

from psycopg import ClientCursor, Error

from . import perf
from .workloads import accounting, sales
from .workloads.model import Query, Workload

FACT_TABLES = frozenset({"sales_line", "gl_posting"})
HEAP_RELAM = 2
COLUMNAR_RELAM = 9301


def error_details(error: Exception) -> dict:
    return {"message": str(error), "sqlstate": getattr(error, "sqlstate", None)}


def setup(cursor: ClientCursor, workload: Workload, columnar_tables: frozenset[str]) -> dict:
    schema = workload.name
    expected = {table.name: COLUMNAR_RELAM if table.name in columnar_tables else HEAP_RELAM
                for table in workload.tables}
    result = {"schema": schema, "expected_relam": expected, "status": "failed"}
    try:
        perf.load(cursor, workload, analyze=False, columnar_tables=columnar_tables)
    except Error as error:
        return {**result, "phase": "load", "error": error_details(error)}

    try:
        cursor.execute(
            """
            SELECT c.relname, c.relam::bigint
            FROM pg_catalog.pg_class c
            JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
            WHERE n.nspname = %s AND c.relkind = 'r'
            """,
            (schema,),
        )
        actual = dict(cursor.fetchall())
    except Error as error:
        return {**result, "phase": "layout", "error": error_details(error)}
    if actual != expected:
        return {**result, "phase": "layout", "relam": actual,
                "error": {"message": "catalog table layouts differ from the expected layouts"}}
    return {**result, "relam": actual, "status": "pass"}


def answer(cursor: ClientCursor, query: Query) -> dict:
    try:
        cursor.execute(query.sql)
        rows = cursor.fetchall()
    except Error as error:
        result = {"status": "sql_error", "error": error_details(error)}
    else:
        wire = cursor.pgresult
        # Table OIDs differ between schemas. Compare the output shape and type metadata.
        descriptors = [{"name": wire.fname(i).decode(), "oid": wire.ftype(i),
                        "typmod": wire.fmod(i), "size": wire.fsize(i), "format": wire.fformat(i)}
                       for i in range(wire.nfields)]
        problem = perf.difference(rows, query.expected)
        result = {"status": "mismatch" if problem else "pass", "descriptors": descriptors,
                  "rows": len(rows), "expected_rows": len(query.expected), "row_difference": problem}
    try:
        cursor.execute("EXPLAIN " + query.sql)
        result["plan"] = {"kind": "planned", "lines": [line for (line,) in cursor.fetchall()]}
    except Error as error:
        result["plan"] = {"kind": "unavailable", "error": error_details(error)}
    return result


def check(cursor: ClientCursor) -> dict:
    """Load both scopes, then check ordered answers and compare their descriptors."""
    fixtures = perf.workloads((sales, accounting))
    tables = tuple(table for fixture in fixtures for table in fixture.tables)
    queries = {query.name: {"workload": fixture.name, "arms": {}}
               for fixture in fixtures for query in fixture.queries}
    arms = {}
    for arm, fact_tables in (("heap", frozenset()), ("columnar", FACT_TABLES)):
        arms[arm] = setup(cursor, Workload(f"parity_{arm}", tables, ()), fact_tables)
        for fixture in fixtures:
            for query in fixture.queries:
                result = (answer(cursor, query) if arms[arm]["status"] == "pass"
                          else {"status": "not_run"})
                queries[query.name]["arms"][arm] = result

    for query in queries.values():
        heap, alternate = (query["arms"][arm] for arm in ("heap", "columnar"))
        descriptors_match = None
        if "descriptors" in heap and "descriptors" in alternate:
            descriptors_match = heap["descriptors"] == alternate["descriptors"]
        query["descriptors_match"] = descriptors_match
        query["pass"] = descriptors_match is True and heap["status"] == alternate["status"] == "pass"

    return {"arms": arms, "queries": queries,
            "pass": all(arm["status"] == "pass" for arm in arms.values())
            and all(query["pass"] for query in queries.values())}
