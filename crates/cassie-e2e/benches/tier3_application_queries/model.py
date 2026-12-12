"""Deterministic fixtures and their independently calculated answers."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Union

Value = Union[int, str, None]
Row = tuple[Value, ...]


@dataclass(frozen=True)
class Table:
    name: str
    columns: str
    rows: tuple[Row, ...]
    indexes: tuple[str, ...] = ()
    columnar: bool = False


@dataclass(frozen=True)
class Query:
    name: str
    sql: str
    expected: tuple[Row, ...]
    graph_sql: str | None = None


@dataclass(frozen=True)
class Workload:
    name: str
    tables: tuple[Table, ...]
    queries: tuple[Query, ...]
    graph_ddl: tuple[str, ...] = ()
