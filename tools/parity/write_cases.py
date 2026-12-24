"""The write cases: what each request sends and which rows it must leave behind.

Every case writes the sales workload's `sales_line` table, with its primary key,
three foreign keys and secondary index. The rows a server must hold afterwards
are worked out here from the same requests, without a server, so that no server
defines its own answer.
"""

from __future__ import annotations

from dataclasses import dataclass
from functools import lru_cache

from psycopg.types.numeric import Int4, Int8

from .perf import WARMUPS
from .workloads import sales
from .workloads.model import Table

MIN_SAMPLES = 20  # The fewest samples whose nearest-rank p95 is not simply the slowest one.
LINE = "sales_line"
CHECKPOINT = "write_checkpoint"
COLUMNS = ("id", "day_id", "region_id", "product_id", "units",
           "gross_cents", "discount_cents", "net_cents", "channel")
WRITTEN = {LINE: COLUMNS, CHECKPOINT: ("projector", "position")}  # The first column is the key.
CHANNELS = ("web", "store", "reseller")
NEW_KEY = 1_000_000  # Above every loaded id.
CONNECTION_KEYS = 10_000_000  # New ids reserved for each connection.
STRIDE = 97  # Coprime to the loaded row count: existing keys spread out and do not repeat.

_INSERT = f"INSERT INTO {LINE} ({', '.join(COLUMNS)}) VALUES "
_ROW = f"({', '.join(['%s'] * len(COLUMNS))})"
_ON_CONFLICT = " ON CONFLICT (id) DO UPDATE SET " + ", ".join(f"{c} = EXCLUDED.{c}" for c in COLUMNS[1:])


@dataclass(frozen=True)
class Statement:
    """One exchange. A statement with parameters is prepared once per connection."""

    sql: str
    params: tuple = ()
    rows: int | None = None  # The row count the command tag must report.

    @property
    def prepare(self) -> bool:
        return bool(self.params)


@dataclass(frozen=True)
class Copy:
    sql: str
    data: str
    rows: int


@dataclass(frozen=True)
class Put:
    """Insert or replace a row."""

    table: str
    row: tuple


@dataclass(frozen=True)
class Patch:
    table: str
    key: int
    changes: tuple[tuple[int, object], ...]  # (column index, new value)


@dataclass(frozen=True)
class Remove:
    table: str
    key: int


@dataclass(frozen=True)
class Request:
    """What one sample times, and what it changes."""

    steps: tuple[Statement | Copy, ...]
    effects: tuple[Put | Patch | Remove, ...]


@lru_cache(maxsize=1)
def _sales() -> dict[str, Table]:
    return {table.name: table for table in sales.build(1, 42).tables}


def _row(key: int, variant: int = 0) -> tuple:
    """A sales line with this key; another `variant` gives it other values."""
    seed = key + variant
    calendar, products = _sales()["sales_calendar"].rows, _sales()["sales_products"].rows
    product_id, _, _, price = products[seed % len(products)]
    units = 1 + seed % 5
    gross = units * price
    discount = gross * (seed % 3) * 5 // 100
    return (key, calendar[seed % len(calendar)][0], 1 + seed % len(_sales()["sales_regions"].rows),
            product_id, units, gross, discount, gross - discount, CHANNELS[seed % len(CHANNELS)])


def _new_rows(connection: int, number: int, count: int) -> list[tuple]:
    first = NEW_KEY + connection * CONNECTION_KEYS + number * count
    return [_row(first + offset) for offset in range(count)]


def _existing_keys(number: int, count: int) -> list[int]:
    loaded = len(_sales()[LINE].rows)
    return [(number * count + offset) * STRIDE % loaded + 1 for offset in range(count)]


def _insert(rows: list[tuple], suffix: str = "") -> Statement:
    params = tuple(Int4(value) if isinstance(value, int) else value for row in rows for value in row)
    return Statement(_INSERT + ", ".join([_ROW] * len(rows)) + suffix, params, len(rows))


def _puts(rows: list[tuple]) -> tuple[Put, ...]:
    return tuple(Put(LINE, row) for row in rows)


def _event(case: Case, connection: int, number: int) -> Request:
    """One projector event: a row and its checkpoint in five exchanges (#1630)."""
    row, position = _new_rows(connection, number, 1)[0], number + 1
    return Request(
        (Statement("BEGIN"),
         Statement("SET LOCAL cassie.projection_write_mode = 'replayable'"),
         _insert([row]),
         Statement(f"UPDATE {CHECKPOINT} SET position = %s WHERE projector = %s",
                   (Int8(position), Int4(connection)), 1),
         Statement("COMMIT")),
        (Put(LINE, row), Patch(CHECKPOINT, connection, ((1, position),))),
    )


def _inserts(case: Case, connection: int, number: int) -> Request:
    rows = _new_rows(connection, number, case.rows)
    return Request((_insert(rows),), _puts(rows))


def _new_values(key: int, number: int) -> tuple[int, int]:
    """Units and net cents that no loaded row has together."""
    return 6 + number % 3, 100 + key % 1000


def _update(case: Case, connection: int, number: int) -> Request:
    key = _existing_keys(number, 1)[0]
    units, net = _new_values(key, number)
    statement = Statement(f"UPDATE {LINE} SET units = %s, net_cents = %s WHERE id = %s",
                          (Int4(units), Int4(net), Int4(key)), 1)
    return Request((statement,), (Patch(LINE, key, ((4, units), (7, net))),))


def _update_from(case: Case, connection: int, number: int) -> Request:
    changes = [(key, *_new_values(key, number)) for key in _existing_keys(number, case.rows)]
    values = ", ".join(["(%s::integer, %s::integer, %s::integer)"] * len(changes))
    statement = Statement(
        f"UPDATE {LINE} AS s SET units = v.units, net_cents = v.net_cents "
        f"FROM (VALUES {values}) AS v (id, units, net_cents) WHERE s.id = v.id",
        tuple(Int4(value) for change in changes for value in change), case.rows)
    return Request((statement,), tuple(Patch(LINE, key, ((4, units), (7, net))) for key, units, net in changes))


def _delete(case: Case, connection: int, number: int) -> Request:
    key = _existing_keys(number, 1)[0]
    return Request((Statement(f"DELETE FROM {LINE} WHERE id = %s", (Int4(key),), 1),), (Remove(LINE, key),))


def _upsert(case: Case, connection: int, number: int) -> Request:
    """Half the rows replace loaded ones and half are new; a single row replaces one."""
    existing = max(case.rows // 2, 1)
    rows = [_row(key, number + 1) for key in _existing_keys(number, existing)]
    rows += _new_rows(connection, number, case.rows - existing)
    return Request((_insert(rows, _ON_CONFLICT),), _puts(rows))


def _copy(case: Case, connection: int, number: int) -> Request:
    rows = _new_rows(connection, number, case.rows)
    data = "".join(",".join(map(str, row)) + "\n" for row in rows)
    sql = f"COPY {LINE} ({', '.join(COLUMNS)}) FROM STDIN WITH (FORMAT csv)"
    return Request((Copy(sql, data, len(rows)),), _puts(rows))


_BUILDERS = {"event": _event, "insert": _inserts, "update": _update, "delete": _delete,
             "upsert": _upsert, "copy": _copy, "update_from": _update_from}


@dataclass(frozen=True)
class Case:
    name: str
    kind: str
    rows: int = 1  # Rows one request writes to `sales_line`.
    connections: int = 1
    separate_tables: bool = False
    divisor: int = 1  # Takes this many times fewer samples than the other cases, down to the minimum.
    warmups: int = WARMUPS

    def samples(self, pairs: int) -> int:
        """Timed requests for each connection in one trial."""
        return max(MIN_SAMPLES, pairs // self.divisor)

    def request(self, connection: int, number: int) -> Request:
        return _BUILDERS[self.kind](self, connection, number)

    @property
    def schemas(self) -> int:
        return self.connections if self.separate_tables else 1

    def schema_of(self, connection: int) -> int:
        return connection if self.separate_tables else 0

    def connections_of(self, schema: int) -> tuple[int, ...]:
        return tuple(c for c in range(self.connections) if self.schema_of(c) == schema)

    def tables(self, schema: int) -> tuple[Table, ...]:
        """The sales tables and one checkpoint row for each connection that writes this schema."""
        checkpoint = Table(CHECKPOINT, "projector INTEGER PRIMARY KEY, position BIGINT NOT NULL",
                           tuple((connection, 0) for connection in self.connections_of(schema)))
        return (*_sales().values(), checkpoint)


CASES = (
    Case("event_1_connection", "event"),
    Case("insert_1_row", "insert"),
    Case("update_by_key", "update"),
    Case("delete_by_key", "delete"),
    Case("upsert_1_row", "upsert"),
    Case("upsert_100_rows", "upsert", rows=100),
    Case("insert_100_rows", "insert", rows=100),
    Case("insert_1000_rows", "insert", rows=1000, divisor=2),
    Case("copy_10000_rows", "copy", rows=10_000, divisor=5),
    Case("update_from_100_keys", "update_from", rows=100),
    *(Case(f"event_{connections}_connections_{layout}_table{'s' if separate else ''}", "event",
           connections=connections, separate_tables=separate)
      for connections in (4, 8) for layout, separate in (("one", False), ("separate", True))),
)


def expected(case: Case, schema: int, requests: int) -> dict[str, list[tuple]]:
    """The written tables of `schema`, ordered by key, after each of its connections sent `requests`."""
    state = {table.name: {row[0]: row for row in table.rows}
             for table in case.tables(schema) if table.name in WRITTEN}
    for connection in case.connections_of(schema):
        for number in range(requests):
            for effect in case.request(connection, number).effects:
                rows = state[effect.table]
                if isinstance(effect, Put):
                    rows[effect.row[0]] = effect.row
                elif isinstance(effect, Remove):
                    del rows[effect.key]
                else:
                    row = list(rows[effect.key])
                    for column, value in effect.changes:
                        row[column] = value
                    rows[effect.key] = tuple(row)
    return {table: [rows[key] for key in sorted(rows)] for table, rows in state.items()}
