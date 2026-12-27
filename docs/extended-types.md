# Extended types

The native `ExtendedType` lane carries families beyond Cassie's original
float8/document scalar set: `real`, exact `numeric`, network and hardware
addresses, `pg_lsn`, bit strings, and extended temporal types. Each family has
its own identity and codec while sharing typed evaluation and storage dispatch.

## Representation

| Layer | Carrier |
| --- | --- |
| Schema | `DataType::Extended(ExtendedType)` |
| Rows inside the engine | `Value::Typed(TypedValue)` (native, e.g. `f32`) |
| Evaluator | `ScalarValue::Typed(TypedValue)` |
| Ordering, grouping, joins, index keys | `SemanticValue::Typed(TypedKey)` with PostgreSQL order |
| Storage | Extended schema fields use row-blob tag `TYPE_EXTENDED`: type OID, then that type's PostgreSQL binary form |
| Result rows (embedded API, pgwire text) | `Value::String` with the PostgreSQL text output |
| pgwire binary | the family's PostgreSQL `send`/`recv` format |

Plain `date`, `time` and `timestamp` schema columns keep their existing
identities and row-blob tags even though their values are evaluated natively.
Precision-qualified forms and timezone-bearing temporal declarations use the
extended type identity. See [Type Contract](type-contract.md) for the current
OID, length and storage inventory.

The public result boundary renders text because PostgreSQL's text protocol
does; inside the engine values stay native so comparison never re-parses text.

## Adding a family

1. Add the variant to `ExtendedType` (`src/types/extended.rs`) with its name,
   `typname`, OID, `typlen`, category and comparison family, and resolve its SQL
   spellings in `from_sql_name`.
2. Add its carrier to `TypedValue` and its key to `TypedKey`
   (`src/types/typed.rs`).
3. Implement the family module `src/types/extended/<family>.rs`: text input
   (with PostgreSQL's SQLSTATEs), canonical text output, an order key, binary
   send/receive and casts from neighbouring types.
4. Register it in `BUILTIN_TYPES` (`src/types/builtin.rs`) with `extended_type`.
5. Unit-test the laws in the family module (output of parsed input is
   canonical, order matches PostgreSQL, binary round-trips) against the
   PostgreSQL 19.0 reference, then the SQL and wire behavior in the owning suites.

Operators, functions and aggregates over the family are added in the evaluator
and binder by the family's owning issue.

## Families with their own operators

`inet`/`cidr`, `macaddr`/`macaddr8`, `pg_lsn` and `bit`/`bit varying`
select operators by operand type. The parser keeps PostgreSQL's spellings
(`<<`, `>>`, `&`, `|`, `#`, `||`, and `BinaryOp::Typed` for `<<=`, `>>=`,
`&&`); `BinaryOp::typed_operator` names the family operator and
`types::extended::operations` evaluates it and reports its result type for
binding. Comparisons use each family's `TypedKey` order: `inet` and `cidr`
share `network_cmp`, `bit` and `bit varying` share `bit_cmp`.

`bit(n)` and `bit varying(n)` carry their length in the type
(`ExtendedType::Bit { length }`); `None` is the unconstrained type of a
`B'...'`/`X'...'` constant. Storage and parameter input apply the length as
an assignment (`22026` on mismatch); `CAST` pads or truncates.

## NUMERIC

`ExtendedType::Numeric(Option<NumericTypmod>)` carries the declared
`(precision, scale)`; values are `mantissa * 10^-scale` big integers with
PostgreSQL's display scale (`src/types/extended/numeric.rs`). Arithmetic and
result scales follow `numeric.c` (`numeric_math.rs`); result types of
operators, `sum`/`avg` and CASE/UNION branches come from `numeric_types.rs`.
Decimal literals are `numeric`; the binder folds a decimal literal compared
with a `double precision` operand to float8. Integral `numeric` values share
the integer semantic key so int/numeric joins, grouping and set operations
agree.
## Temporal family

`date`, `time`, `timetz`, `timestamp`, `timestamptz` and `interval` are
carried natively (`TypedValue::Date(i32)` days since 2000-01-01,
`Time(i64)`/`Timestamp(i64)`/`TimestampTz(i64)` microseconds,
`TimeTz { time, zone }` with PostgreSQL's seconds-west zone, and
`Interval { months, days, micros }`), with `i32::MIN`/`MAX` and
`i64::MIN`/`MAX` as `-infinity`/`infinity`. The port of PostgreSQL's
`datetime.c`, `timestamp.c` and `formatting.c` lives in
`src/types/extended/temporal/`:

| Module | Responsibility |
| --- | --- |
| `calendar` | Julian-day calendar, ISO weeks, typmod rounding |
| `tokens`, `decode`, `time_input` | `ParseDateTime`, `DecodeDateTime`, `DecodeTimeOnly` |
| `interval`, `interval_input` | interval output styles, ordering, arithmetic, `DecodeInterval`, ISO 8601 |
| `encode` | `DateStyle` output (ISO, SQL, Postgres, German) |
| `zone` | IANA zones from the bundled tz database (`jiff`), POSIX rules, fixed offsets, abbreviations; DST gaps take the earlier offset and folds the later one |
| `ops` | `+ - * /` overloads and cross-type comparison |
| `functions`, `format` | `date_trunc`, `date_part`, `date_bin`, `age`, `make_*`, `to_char`, `to_date`, `to_timestamp` |
| `session` | the statement's `TimeZone`, `DateStyle`, `IntervalStyle`, `timezone_abbreviations` and clocks |

Columns declared `date`, `time` or `timestamp` without a precision keep their
existing schema types and storage; their values are read natively. Explicit
`TIME` and `TIMESTAMP` declarations accept optional precision and explicit
`WITH TIME ZONE` or `WITHOUT TIME ZONE` suffixes, preserving the documented
OIDs and typmods. The pgwire
regression `should_bind_temporal_zone_columns_with_native_metadata` exercises
create, insert and readback for all four temporal families.

As in PostgreSQL, a `time` compares with an `interval` as the interval since
midnight, in conditions, lists, subqueries and joins:
`time '10:00' = interval '10 hours'`. Such a comparison uses no index.

Each statement installs a `TemporalSession` into its
`QueryExecutionControls` (`CassieSession::with_statement_text`): input without
an explicit zone, `timestamptz` output, calendar arithmetic and `now()` use
it. `now()`/`transaction_timestamp()` are fixed for an explicit transaction,
`statement_timestamp()` per statement and `clock_timestamp()` per call;
statements that read the clock bypass the result cache.

### TIMETZ binary receive boundary (PostgreSQL 18.6)

The binary payload is an i64 time in microseconds followed by an i32 zone in
seconds west. PostgreSQL 18.6 accepts time from 0 through 86,400,000,000 and
zone values strictly between -57,600 and +57,600. It checks time first (22008,
`time out of range`), then zone (22009, `time zone displacement out of range`),
then rejects unread bytes. A short frame is 08P01; excess bytes on otherwise
valid data are 22P03. The current Cassie public receiver accepts out-of-range
values, and its formatter can overflow while negating `i32::MIN`; the correction
must cover the public receiver and wire paths, preserving short/error/excess
precedence and same-session recovery. Oracle receipts:
`target/scalar-oracle/timetz-binary-{boundaries,precedence}.txt`. Implementation
and executable qualification remain pending.

Jev selected (0.99) a private typed checked receiver with existing public
String-result wrappers; wire binary errors retain 22008/22009 through the
existing typed error handoff, and COPY maps only TIMETZ's typed input errors
without changing unrelated OIDs. The checks preserve time-before-zone and
validation-before-excess order. Public callers (0.75), wire priority (0.88),
recovery (0.70), bounded diagnostic ownership (0.59) and COPY scope (0.42)
require focused source and regression checks. Fixed-size diagnostic Strings
are not claimed as pre-admitted. Tests are authored and unexecuted. Receipt:
`target/assembly-review/timetz-receive-{request,response}.json`.

The public `TimeTz` struct still permits direct construction with arbitrary
fields; binary receive validation does not validate already constructed Rust
values. Their formatting and ordering invariants are a separate pending public
API contract, including `i32::MIN` zone negation and i64 arithmetic overflow.

A separate PostgreSQL 18.6 binary COPY probe confirms that TIMETZ COPY reports
08P01 on short fields, 22P03 on valid-prefix excess, and 22008/22009 on invalid
values before excess. These TIMETZ-only COPY diagnostics use the same bounded
fixed messages; unrelated OID error mappings are unchanged. Receipt:
`target/scalar-oracle/timetz-copy-binary.txt`.

TIMETZ array elements retain the same typed receive errors in binary Bind and
COPY; excess data identifies the flattened one-based element ordinal, including
multidimensional arrays. PostgreSQL 18.6 also reports an invalid earlier element
before a later missing one in the probed case. The general binary array decoder's
scratch admission and interruption remain separately pending. Receipts:
`target/scalar-oracle/timetz-array-copy-{binary,order}.txt`.
