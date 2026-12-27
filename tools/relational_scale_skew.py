"""Streaming fixtures, matched SQL and independent answer oracles for #1751."""

from __future__ import annotations

from collections.abc import Callable, Iterator
from dataclasses import dataclass
from itertools import islice, product
from typing import Literal

from .parity.workloads.model import Row

SCALES = (10_000, 100_000, 250_000)
_SELECTIVITIES = (1, 10, 50)
_SCORE_CYCLE = 1_000
_GROUP_MULTIPLIER = 73
_HOT_OWNER = 0
_JOIN_PAGE_SIZE = 50

Comparison = Literal["postgres", "duckdb"]
Engine = Literal["cassie", "postgres", "duckdb"]


@dataclass(frozen=True)
class Table:
    name: str
    columns: str
    rows: Callable[[], Iterator[Row]]
    indexes: tuple[str, ...] = ()
    cassie_columnar: bool = False

    def ddl(self, engine: Engine) -> tuple[str, ...]:
        storage = " USING columnar" if engine == "cassie" and self.cassie_columnar else ""
        return (f"CREATE TABLE {self.name} ({self.columns}){storage}", *self.indexes)


@dataclass(frozen=True)
class Fixture:
    comparison: Comparison
    tables: tuple[Table, ...]
    sql: str
    parameters: tuple[int, ...]
    expected: tuple[Row, ...]

    def query(self, engine: Engine) -> str:
        """Return the statement with markers for DuckDB or psycopg."""
        return self.sql if engine == "duckdb" else self.sql.replace("?", "%s")


@dataclass(frozen=True)
class IndexedPage:
    selectivity: int
    limit: int

    def fixture(self, row_count: int) -> Fixture:
        score_bound = self.selectivity * _SCORE_CYCLE // 100

        def rows() -> Iterator[Row]:
            for ordinal in range(row_count):
                yield f"{ordinal:06d}", ordinal % _SCORE_CYCLE

        # Visit only qualifying ordinals in the requested order and stop at the page limit.
        ordered = (
            (f"{ordinal:06d}", score)
            for score in range(score_bound)
            for ordinal in range(score, row_count, _SCORE_CYCLE)
        )
        table = Table(
            name="scale_pages",
            columns="id TEXT PRIMARY KEY, score INTEGER NOT NULL",
            rows=rows,
            indexes=("CREATE INDEX scale_pages_score_id ON scale_pages (score, id)",),
        )
        return Fixture(
            comparison="postgres",
            tables=(table,),
            sql="SELECT id, score FROM scale_pages WHERE score < ? ORDER BY score, id LIMIT ?",
            parameters=(score_bound, self.limit),
            expected=tuple(islice(ordered, self.limit)),
        )


@dataclass(frozen=True)
class GroupReport:
    selectivity: int
    group_count: int

    def fixture(self, row_count: int) -> Fixture:
        score_bound = self.selectivity * _SCORE_CYCLE // 100

        def rows() -> Iterator[Row]:
            for ordinal in range(row_count):
                cycle, score = divmod(ordinal, _SCORE_CYCLE)
                label = (ordinal * _GROUP_MULTIPLIER + cycle) % self.group_count
                yield f"{ordinal:06d}", score, f"{label:03d}", ordinal

        # Each successive row at the same score advances the label by one cycle's stride.
        stride = _SCORE_CYCLE * _GROUP_MULTIPLIER + 1
        groups: dict[int, tuple[int, int]] = {}
        for score in range(score_bound):
            for cycle, ordinal in enumerate(range(score, row_count, _SCORE_CYCLE)):
                label = (score * _GROUP_MULTIPLIER + cycle * stride) % self.group_count
                count, total = groups.get(label, (0, 0))
                groups[label] = count + 1, total + ordinal

        table = Table(
            name="scale_reports",
            columns="id TEXT PRIMARY KEY, score INTEGER NOT NULL, status TEXT NOT NULL, amount INTEGER NOT NULL",
            rows=rows,
            cassie_columnar=True,
        )
        return Fixture(
            comparison="duckdb",
            tables=(table,),
            sql="SELECT status, COUNT(*), SUM(amount) FROM scale_reports "
            "WHERE score < ? GROUP BY status ORDER BY status",
            parameters=(score_bound,),
            expected=tuple((f"{label:03d}", *groups[label]) for label in sorted(groups)),
        )


@dataclass(frozen=True)
class Fanout:
    hot_orders: int

    def fixture(self, row_count: int) -> Fixture:
        def owners() -> Iterator[Row]:
            for owner in range(row_count):
                yield owner, f"owner-{owner:06d}"

        def orders() -> Iterator[Row]:
            for ordinal in range(row_count):
                owner = _HOT_OWNER if ordinal < self.hot_orders else ordinal - self.hot_orders + 1
                yield f"{ordinal:06d}", owner, ordinal

        tables = (
            Table("scale_owners", "owner_id INTEGER PRIMARY KEY, name TEXT NOT NULL", owners),
            Table(
                "scale_orders",
                "order_id TEXT PRIMARY KEY, owner_id INTEGER NOT NULL, amount INTEGER NOT NULL",
                orders,
            ),
        )
        return Fixture(
            comparison="duckdb",
            tables=tables,
            sql="SELECT o.order_id, u.name, o.amount FROM scale_orders o "
            "JOIN scale_owners u ON o.owner_id = u.owner_id "
            "WHERE u.owner_id = ? ORDER BY o.order_id LIMIT ?",
            parameters=(_HOT_OWNER, _JOIN_PAGE_SIZE),
            expected=tuple(
                (f"{ordinal:06d}", f"owner-{_HOT_OWNER:06d}", ordinal)
                for ordinal in range(min(row_count, self.hot_orders, _JOIN_PAGE_SIZE))
            ),
        )


CASES = (
    tuple(IndexedPage(pct, limit) for pct, limit in product(_SELECTIVITIES, (20, 100, 500)))
    + tuple(GroupReport(pct, groups) for pct, groups in product(_SELECTIVITIES, (4, 64, 512)))
    + (Fanout(1), Fanout(16), Fanout(64))
)
