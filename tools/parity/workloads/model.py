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


@dataclass(frozen=True)
class Query:
    name: str
    sql: str
    expected: tuple[Row, ...]


@dataclass(frozen=True)
class Workload:
    name: str
    tables: tuple[Table, ...]
    queries: tuple[Query, ...]
