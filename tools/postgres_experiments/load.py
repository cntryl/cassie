"""Install the same relational fixtures using bounded multi-row INSERTs."""

from __future__ import annotations

from time import perf_counter_ns

from psycopg import ClientCursor, Error, sql

from .measure import describe_error
from .model import Workload

INSERT_BATCH = 250


def schema_name(workload: Workload, layout: str) -> str:
    return f"{workload.name}_{layout}"


def use_schema(cursor: ClientCursor, workload: Workload, layout: str) -> None:
    cursor.execute(sql.SQL("SET search_path TO {}").format(sql.Identifier(schema_name(workload, layout))))


def load(
    cursor: ClientCursor, workload: Workload, *, columnar: bool = False, analyze: bool = False
) -> dict:
    layout = "columnar" if columnar else "relational"
    statement = sql.SQL("CREATE SCHEMA {}").format(sql.Identifier(schema_name(workload, layout)))
    phase = "schema"
    start = perf_counter_ns()
    try:
        cursor.execute(statement)
        use_schema(cursor, workload, layout)

        phase = "create_tables"
        for table in workload.tables:
            storage = sql.SQL(" USING columnar") if columnar and table.columnar else sql.SQL("")
            statement = sql.SQL("CREATE TABLE {} ({}){}").format(
                sql.Identifier(table.name), sql.SQL(table.columns), storage
            )
            cursor.execute(statement)
        schema_ms = (perf_counter_ns() - start) / 1_000_000

        phase = "indexes"
        start = perf_counter_ns()
        for table in workload.tables:
            for index_sql in table.indexes:
                statement = sql.SQL(index_sql)
                cursor.execute(statement)
        index_ms = (perf_counter_ns() - start) / 1_000_000

        phase = "inserts"
        start = perf_counter_ns()
        for table in workload.tables:
            insert = sql.SQL("INSERT INTO {} VALUES ").format(sql.Identifier(table.name))
            for offset in range(0, len(table.rows), INSERT_BATCH):
                rows = table.rows[offset:offset + INSERT_BATCH]
                row_format = sql.SQL("({})").format(sql.SQL(", ").join([sql.Placeholder()] * len(rows[0])))
                statement = insert + sql.SQL(", ").join([row_format] * len(rows))
                cursor.execute(statement, tuple(cell for row in rows for cell in row))
        insert_ms = (perf_counter_ns() - start) / 1_000_000

        phase = "analyze"
        start = perf_counter_ns()
        if analyze:
            statement = sql.SQL("ANALYZE")
            cursor.execute(statement)
        analyze_ms = (perf_counter_ns() - start) / 1_000_000 if analyze else None

        phase = "verify_counts"
        actual_counts = {}
        for table in workload.tables:
            statement = sql.SQL("SELECT COUNT(*) FROM {}").format(sql.Identifier(table.name))
            cursor.execute(statement)
            actual_counts[table.name] = cursor.fetchone()[0]
            if actual_counts[table.name] != len(table.rows):
                return {
                    "status": "mismatch",
                    "phase": phase,
                    "table": table.name,
                    "expected": len(table.rows),
                    "actual": actual_counts[table.name],
                }
    except Error as error:
        return {
            "status": "error", "phase": phase, "sql_template": statement.as_string(cursor),
            **describe_error(error),
        }

    return {
        "status": "loaded",
        "schema_ms": schema_ms,
        "insert_ms": insert_ms,
        "index_ms": index_ms,
        "index_order": "before_inserts",
        "analyze_ms": analyze_ms,
        "rows": actual_counts,
        "columnar_tables": [table.name for table in workload.tables if columnar and table.columnar],
    }
