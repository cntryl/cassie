# Transaction-owned COPY FROM owner (#833, #826)

COPY FROM in an explicit transaction binds a single admitted command owner at
entry. That owner carries a transaction-generation and target-identity fence,
the descriptor/catalog including the transaction's own DDL, and the owning
same-database-family storage scope. CopyInResponse column descriptors, text,
CSV and binary decoding, default and constraint evaluation, and statement
batch ingestion use that same owner through CopyDone. Do not re-resolve a name
against published Main after accepting the stream. If the originating
transaction/generation, target identity, catalog authority or storage overlay
has changed before the atomic fork capture, fail COPY before any row or sequence
side effect. A parent mutation after capture makes fork publication fail without
publishing rows or redirecting the target; sequence values actually consumed by
the failed statement remain nontransactional, matching PostgreSQL. Session
recovery and cancellation remain unchanged. Existing published COPY targets and unaffected
COPY after unrelated transactional DDL remain accepted. The 2026-11-09
REPEATABLE READ replacement boundary below is an explicit exception.

The selected route reuses Cassie's admitted catalog snapshot/descriptor owner,
query interruption and deadline authority, bounded COPY input buffers,
statement mutation fork and transaction-owned sequence cursor. The owner and
all retained descriptors remain charged through the final COPY worker or
connection retirement. Rows and catalog/storage effects publish atomically in
the same existing Midge database family; rollback, savepoints, failed rows,
resource admission and cancellation do not expose partial rows. The current
published Midge 0.5.2 APIs and existing Cassie storage overlay must be checked
for each required operation; no new Midge source, storage abstraction,
persistent representation or cross-database transaction is selected. Any
unavailable prerequisite remains a named pending blocker, not a silent fallback.

PostgreSQL 18.6 reference observations: inside BEGIN, creating a SERIAL table
and copying alpha/beta returns `COPY 2`, exposes rows `(1,alpha),(2,beta)`,
sets currval/lastval to 2 and after commit advances to 3. A COPY with first
valid row then invalid integer returns `22P02`; rollback to its savepoint leaves
zero rows, while the next sequence value is 2. Dropping a published table,
recreating the same name with a different schema and copying into it targets
the replacement; rolling back restores the original row. Raw oracle receipt:
`target/scalar-oracle/staged-copy-owner.txt` in the temporal worktree.

Jev selected the single pinned owner with probability 1.00. Its 0.87 gap
requires focused text/CSV/binary, same-name drop/recreate, owner-generation
change between CopyInResponse and CopyDone, staged defaults and sequence
history, unrelated DDL, cancellation/error protocol recovery and same-family
publication probes. Before implementation, author subsystem-specific
regressions with these properties; they remain unexecuted until the combined
local validation gate. This increment alone does not complete #833 or #826.

Jev selected this timing distinction (0.95): validation and fork capture are
one transaction-locked step, while a concurrent change after capture is caught
by the existing fork publication fence. Its 0.77 gap requires a synchronized
post-capture parent mutation probe that checks zero row publication, no target
redirection, preserved nextval for a still-live identity, recovery and
cancellation. Receipt `target/assembly-review/staged-copy-sideeffects-*.json`.
The immutable storage snapshot compares all staged keys, values, expected
preimages, TTLs and epoch selections with interruption checks; cursor values
remain deliberately shared/nontransactional and in-flight pairs stay leased.

The pinned owner lives for the complete input stream, so its initiating query
deadline also bounds stream retention. Jev selected (0.99) an idle-tag deadline
that returns the existing `DeadlineExceeded` error, and a connection close when
the deadline expires after any frontend frame tag has been consumed but the
frame is incomplete. Closing releases the owner without emitting a response into
a partially consumed frame. Existing explicit CancelRequest handling continues
to finish an already admitted frame. Required unexecuted probes cover idle
error/recovery, partial length and body stalls/close and owner release, a frame
completion concurrent with expiry, CancelRequest overlap, and timeout disabled;
the Jev gap was 0.81. Receipt: `target/assembly-review/copy-deadline-*.json`.

When readiness and expiry are both observable in the same poll, a complete
frame takes precedence over the deadline; a ready explicit cancellation takes
precedence over an idle tag. After the tag is consumed, expiry closes even if
an explicit cancellation is also pending, since cancellation cannot safely
reply until the incomplete frame has been consumed. With the timeout disabled
there is no timer, and the existing cancellation and frame semantics apply. The
idle deadline maps to SQLSTATE 57014 through the ordinary deadline descriptor.

The retained COPY input buffer is admitted to the same request tracker as the
owner before allocation, including simultaneous old and replacement capacities
when it grows; it remains admitted through decoding and ingestion and releases
on success, failure, timeout, or connection retirement. The preexisting wire
reader separately allocates each received frontend frame before handing its
body to COPY, and format/encoding decoding can allocate further scratch and
rows; this increment does not claim those independent allocations are covered.
A live stream also rejects if any of the compared catalog maps changed, even
for unrelated concurrent catalog DDL; catalog changes completed before binding
remain supported. Exact target-specific relaxation remains pending until all
write dependencies and storage-only mutations can be proven equivalent.

Jev selected (1.00) same-tracker admission of the complete wire-frame body
before allocation. If admission fails after the length has been consumed, COPY
drains exactly the remaining frame with fixed scratch before reporting 54000,
so the next frontend message stays aligned; EOF or deadline during that drain
closes the connection. Explicit cancellation still waits until the admitted
frame or rejected frame's drain completes. The returned body reservation stays
live while it overlaps the accumulated stream buffer. CopyFail's temporary
string is admitted as an overlapping decode allocation. Gap 0.87 requires
synchronized admission-denial, drain/recovery, cancellation/deadline, malformed
length, and owner-release probes. Receipt:
`target/assembly-review/copy-frame-admission-*.json`.

Jev selected (0.99) a physical identity fence for catalog descriptors whose
storage ID is zero: pin the actual `RowSchema.relation_id` under the collection
write gate using the originating transaction's storage overlay, then revalidate
that physical ID under the same gate before fork capture and retain the gate
through publication. A zero or absent physical ID cannot prove identity and
must fail closed. Raw public embedded Midge drop/create and
`Cassie::register_collection` can replace storage while recreating an identical
zero-ID catalog descriptor; catalog equality alone is insufficient. Probe
same-name raw recreation, change at the bind/fork boundary, repeatable-read
versus staged descriptor authority, legacy no-ID, interruption and admission;
these probes remain unexecuted. Receipt:
`target/assembly-review/copy-physical-id-*.json`.

The identity read checks the captured same-family storage overlay first, then
a fresh native read of the published row descriptor; a staged tombstone is
absent and a descriptor without `relation_id` fails closed. Decode uses a
bounded checked reader and admits scratch. The Midge `get` result is obtained
before its byte length can be reserved; this pre-existing API overlap remains
separately pending rather than being represented as fully admitted.

Deferred collection cleanup reads current identity through a fallible fresh
transaction in the active DDL overlay. Storage or descriptor decode errors
preserve data and the cleanup marker instead of being interpreted as a missing
replacement. Legacy descriptors with relation ID 0 cannot safely address
relation-owned prefixes shared with other legacy tables, so direct or deferred
physical collection cleanup punts before mutation; no global relation-zero
prefix is reclaimed. Focused regressions for both boundaries remain unexecuted
until the consolidated validation gate.

Catalog/storage snapshot and the first physical-ID pin must be captured while
holding the same collection gate. A target may be provisionally resolved to
choose the gate, but must be resolved again from the gated snapshot; a changed
canonical target causes rejection before CopyInResponse. Merely comparing the
catalog version is insufficient: the public Midge API can recreate physical
storage without changing the catalog. A synchronized replacement between
provisional resolution and capture must either wait for the gate or cause a
stale-owner rejection before the stream starts.

LATIN1 transcoding and explicit UTF-8 validation use the initiating request's
controls, charge the exact retained transcoded capacity before allocation, and
check interruption while scanning and copying in bounded chunks. Text, CSV and
binary row/cell decoding still needs its own admitted owners and bounded
interruption before this increment can be called resource-complete. Published
Midge 0.5.2 `Transaction::get` provides only a synchronous whole-value result;
it exposes no length preflight, caller buffer, admission or cancellation hook,
so native descriptor pre-read admission is an upstream API limitation.

Jev selected capacity-coupled, query-admitted row/cell owners for each text,
CSV, and binary parser, with separately admitted typed-conversion scratch
(0.71); it rejected an unproved global payload multiplier. Focused unexecuted
coverage must preserve NULL/default/quote/encoding/on-error behavior, typed
binary expansion and malformed-error precedence, and cover cancellation and
input/frame/output overlap. The COPY WHERE output directory also overlaps
parsed input and must remain charged. Gap 0.92 requires those probes before
any decoder is claimed complete. Receipt:
`target/assembly-review/copy-decoder-*.json`.

The current source draft adds admitted TEXT and shared wire/embedded CSV
row/cell owners; their leases persist through ingestion and their probes remain
unexecuted. Binary typed conversions and portions of COPY WHERE scratch remain
pending. Search-path canonicalization is bounded and admitted, while
existing `namespace_exists` and relation-resolution map scans and temporary
name allocations remain unqualified Cassie-side work.

A COPY frontend tag followed by a malformed length below four or a length above
the frontend frame limit closes the connection without ReadyForQuery: the body
boundary cannot be trusted or would exceed the configured framing limit, so
recovering the connection would reinterpret unread bytes as another message.
Valid frames rejected for query-memory admission are still drained before 54000.

The COPY WHERE accepted-row directory is separately admitted before allocation
and remains live through ingestion while the original decoded-row admission
continues to cover retained cells. Predicate compilation and some per-row
conversion scratch remain separate pending allocations. This bounded
increment does not complete COPY WHERE resource accounting.

Each COPY WHERE row's parameter vector and copied string values are separately
admitted while the decoded input and accepted-output directories remain live.
Fixed-width scalar parsing, SQL expression compilation/evaluation and its
result buffers remain governed by their existing execution controls; unbounded
text parsing and identifier/predicate compilation need their own interruption
proof and are not claimed complete by this increment.

COPY WHERE predicate evaluation must use the initiating COPY request's original
cancellation handle, deadline and memory tracker; per-row `execute_sql` creates
fresh controls and is not sufficient. The selected Cassie-internal route calls
the existing SQL execution core with the retained controls. A synchronized
sleep-entry cancellation probe must observe cancellation inside predicate
execution, rather than merely between rows; it remains unexecuted.

The nested predicate preserves the previous per-row query-admission permit,
metrics and transaction-failure handling, while `execute_sql_core` receives the
same COPY controls and publication scope rather than a new tracker or deadline.
Session `statement_timeout` tightens the initiating COPY controls before capture
and stream handling. The exhausted/available query-slot probe remains unexecuted.

Binary COPY now admits row and row-directory capacities and retains each output
String's observed capacity through ingestion. The existing `binary_to_value`
and `value_to_text` codecs allocate and may scan before those output reservations,
and column metadata lookup may clone schema before admission. Typed binary
conversion pre-admission, interruption, and full input/value/output overlap
remain pending; this incremental directory accounting is not binary resource
qualification and is distinct from the Midge native-get API limitation.

Jev selected a controlled catalog-equivalent lookup (0.98) for COPY namespace
and target resolution. Preserve existing `name_matches` behavior: whole-string
ASCII-insensitive equality first; otherwise parse identifier components,
reject malformed input and compare requested components as an ASCII-insensitive
suffix, including quoted components. Ambiguity and canonical ordering must
remain unchanged. Parsing, candidate scanning, result ownership and sorting must
be bounded, admitted and interruption-aware. Gap 0.80 requires unexecuted
probes for exact matches, quoted dots and doubled quotes, case, malformed and
trailing components, suffix collisions, duplicates, growth, and cancellation
during parsing and candidate ordering. Receipt:
`target/assembly-review/catalog-mixed-corrected-*.json`.

COPY WHERE predicate rewriting uses capacity-coupled string owners for the
rewritten expression, escaped identifier scratch and final SELECT text; name
comparison and scanning check interruption at bounded intervals. The expression
and statement text leases remain live through nested evaluation. The schema
column descriptor lookup and SQL parser/planner have their existing independent
admission contracts and are not represented as solved here. Focused unexecuted
probes cover quoted identifiers, doubled quotes, long literals, admission
boundaries, cancellation and preservation of query/error behavior.

A quoted WHERE identifier that is not found still constructs the existing
`UndefinedColumn` error String through its legacy unadmitted diagnostic path.
That error ownership/cancellation case is explicitly pending; the expression
buffer work does not qualify diagnostics, schema descriptor cloning or numeric
cell parsing.

Jev selected (0.99) a private COPY diagnostic owner for an unknown quoted
WHERE column: the admitted identifier remains owned across the blocking-worker
boundary, and its exact 42703 message and complete error frame are admitted and
constructed with bounded copying before write. This avoids changing public
`CassieError`. Input, message and frame reservations overlap until their buffers
retire; cancellation, budget rejection and write failure must release them.
The original input-containing SQL identifier parse errors remain a separate
pending diagnostic boundary. Required exact/just-below budget, UTF-8 unknown
name, cancellation and frame-lifetime probes are authored but unexecuted.
Receipt: `target/assembly-review/copy-diagnostic-owner-*.json`.

Jev selected direct, admitted and chunk-checked binary conversion for OIDs 25,
1042, 1043 and 17 (1.00). The first three preserve the text codec's UTF-8 bytes;
bytea emits `\\x` followed by lowercase hex. All other accepted OIDs retain the
existing codec path and are explicitly pending scratch admission/interruption.
Gap 0.76 requires parity probes for split/invalid/truncated UTF-8, empty and NUL
text, bytea edge bytes, typmod, exact/below budgets, input/output overlap,
frame/trailer/NULL ordering and synchronized cancellation. No tests run.
Receipt: `target/assembly-review/copy-binary-text-*.json`.

Jev selected (1.00) direct admitted stack-decimal output after the existing
fixed-width binary decoder for OIDs 16, 20, 21, 23 and 26. Preserve the existing
nonzero bool behavior, signed integers, unsigned OID, short/excess error order,
and NULL/frame/trailer handling. Gap 0.81 requires all width boundaries,
i64 min/max, u32 max, bool 0/1/ff, malformed sizes, exact/below budgets,
input/output overlap and cancellation; probes are unexecuted. Float, JSON,
array, vector and extended codecs retain existing behavior and remain pending.
Receipt: `target/assembly-review/copy-binary-fixed-*.json`.

Jev selected direct UUID binary conversion (OID 2950, 0.96). Valid 16-byte
input is rendered in a fixed stack buffer and copied once into an exact-capacity
admitted output. Invalid short input and overlong input use the original codec
on the short slice or first 17 bytes respectively, preserving invalid versus
excess diagnostics. Gap 0.80 requires all short lengths, 16/17/larger lengths,
zero/ff/mixed lowercase hyphenation, NULL/trailer order and exact/below-budget
owner lifetime probes. All probes remain unexecuted. Receipt:
`target/assembly-review/copy-binary-uuid-*.json`.

Jev selected (0.95) bounded NAME binary conversion (OID 19): preserve the
existing 63-byte and UTF-8 receive rules, including length rejection before
UTF-8 and the outer codec's 64-byte prefix; copy a valid name once into an
admitted owner. Gap 0.70 requires UTF-8 boundaries, NUL, invalid/64+/short
inputs, exact/below budget and lifetime probes; they remain unexecuted. Other
binary codecs remain pending. Receipt:
`target/assembly-review/copy-binary-name-network-*.json`.

Jev selected (0.95) direct fixed-stack output for binary macaddr (OID 829),
macaddr8 (774) and pg_lsn (3220) after the existing binary decoder validates
width and error order. MAC output uses lowercase colon-separated pairs; pg_lsn
uses unpadded uppercase high/low 32-bit words. Gap 0.59 requires zero/ff/mixed
MAC, zero/one/high-bit/max LSN, short/excess widths, exact/below budgets and
lifetime probes. These probes remain unexecuted. Other codecs remain pending.
Receipt: `target/assembly-review/copy-binary-name-network-*.json`.

Jev selected (0.99) direct admitted binary inet/cidr output (OIDs 869 and 650)
after the original binary decoder validates the input. A fixed stack formatter
must preserve existing IPv4/IPv6 compression, equal-run priority, mapped and
compatible output, and inet/cidr mask rules; output and its lease transfer
together into the row. The maximum address spelling is 39 bytes plus `/128`.
Parity (0.91), validation/error precedence (0.53), stack bound (0.30) and lease
lifetime (0.40) require focused source checks and probes. Malformed diagnostic
scratch and all other unaddressed binary codecs remain pending; these authored
probes have not been executed. Receipt:
`target/assembly-review/copy-binary-inet-{request,response}.json`.

Jev selected (0.92) direct admitted binary REAL output (OID 700) using the
original decoder and stack-backed Rust scientific formatting followed by the
same `-4..6` exponent threshold and digit placement as `real::format_text`.
Keep signed zero, infinities, NaN, short/excess binary error ordering and the
output lease handoff. Formatting parity (0.87), original validation (0.35)
and owner lifetime (0.39) require focused source checks and probes. Float8,
malformed diagnostic scratch and all other unaddressed binary codecs remain
pending. Probes are unexecuted. Receipt:
`target/assembly-review/copy-binary-real-{request,response}.json`.

Jev selected (1.00) a shared stack-backed FLOAT8 formatting core for binary
COPY OID 701, preserving the existing String adapter and exact shortest,
midpoint, exponent and special-value behavior for all callers. Replace the
midpoint mantissa's temporary String with checked digit folding. Parity (0.90),
existing callers (0.83), parser allocation (0.66), owner lifetime (0.53) and
digit-fold semantics (0.32) require focused source checks and probes. The
observed Rust toolchain's formatter and decimal parser use stack-backed paths;
this is toolchain-specific evidence rather than a guarantee for every possible
Rust implementation. Error diagnostic scratch and unrelated codecs remain
pending. Probes are unexecuted. Receipt:
`target/assembly-review/copy-binary-float8-{request,response}.json`.

Jev selected (0.98) direct admitted binary BIT/VARBIT output (OIDs 1560/1562):
check the signed bit length and exact `ceil(bits/8)` payload first, then emit
high bits in order and ignore unused trailing padding, checking interruption
at bounded intervals. The OID codec's typmod is None; malformed input may use
the original codec only on branches that reject before allocating bit storage.
Parity (0.80), malformed fallback (0.78), error order (0.71), interruption
(0.55) and lease lifetime (0.43) require focused source checks and probes.
Other codecs and malformed diagnostic scratch remain pending. Probes are
unexecuted. Receipt:
`target/assembly-review/copy-binary-bits-{request,response}.json`.

Jev selected (0.99) direct admitted binary TIME output (OID 1083) after the
existing decoder's width, range and error checks. A checked stack clock must
match `format_time`, including fractional zero trimming and `24:00:00`;
output and reservation transfer together. Formatting parity (0.80) and owner
lifetime (0.51) require source checks and focused probes. Other temporal OIDs
and error diagnostic scratch remain pending. Probes remain unexecuted. Receipt:
`target/assembly-review/copy-binary-time-{request,response}.json`.

Jev selected (0.99) direct admitted binary DATE output (OID 1082), retaining
the original decoder's width, range, infinity and error checks. Existing
`value_to_text` calls `TypedValue::text()` with the default ISO session; the
checked stack renderer must preserve that ISO year/month/day and BC era output.
Parity (0.78), owner lifetime (0.55), decoder errors (0.41) and default-session
selection (0.38) require source checks and focused probes. Other temporal OIDs
and malformed diagnostic scratch remain pending. Probes remain unexecuted.
Receipt: `target/assembly-review/copy-binary-date-{request,response}.json`.

Jev selected (1.00) direct admitted binary TIMESTAMP output (OID 1114), after
the existing decoder validates width, finite range and infinity. The checked
stack renderer preserves default ISO, BC, fractional seconds and the existing
`timestamp_to_fields` failure text. Parity (0.90), fields failure (0.64),
error ordering (0.60), default session (0.51) and owner lifetime (0.47) require
focused source checks and probes. TIMESTAMPTZ, other temporal codecs and error
diagnostic scratch remain pending. Probes are unexecuted. Receipt:
`target/assembly-review/copy-binary-timestamp-{request,response}.json`.

Jev selected (0.99) direct admitted binary TIMESTAMPTZ output (OID 1184) using
the original extended decoder, which accepts every complete i64 instead of
applying native TIMESTAMP range validation. Existing typed text uses the default
UTC ISO session: append `+00` before ` BC`, preserve infinity sentinels and
`timestamp_to_fields(None)` fallback. Parity (0.69), owner lifetime (0.51),
decoder error ordering (0.44) and UTC selection (0.37) require focused source
checks and probes. Other session-zone output, codecs and malformed diagnostic
scratch remain pending. Probes are unexecuted. Receipt:
`target/assembly-review/copy-binary-timestamptz-{request,response}.json`.

Jev selected (0.99) direct admitted binary TIMETZ output (OID 1266), after the
checked receive boundary from `b11e9640` validates time and zone. A fixed stack
clock and offset reproduce `format_timetz`, including 24:00, fractional
trimming and signed hour/minute/second displacement; the typed TIMETZ error
handoff remains unchanged. Formatting parity (0.86), owner lifetime (0.47),
error handling (0.35) and prerequisite range (0.33) require source checks and
focused probes. Direct arbitrary Rust values, other codecs, and malformed
diagnostic scratch remain pending. Probes remain unexecuted. Receipt:
`target/assembly-review/copy-binary-timetz-{request,response}.json`.

Jev selected (0.97) a shared fallible writer for default Postgres-style
INTERVAL output (binary COPY OID 1186), preserving the existing String adapter,
other styles, infinities, signed component arithmetic, pluralization and
fraction trimming. The original binary decoder remains authoritative; COPY
writes valid output to a checked stack and admits the final String. Formatting
parity (0.86), i64/i32 extrema (0.81), owner lifetime (0.50), other callers
(0.38) and decoder errors (0.33) require focused source checks and probes. Other
codecs and malformed diagnostic scratch remain pending; probes unexecuted.
Receipt: `target/assembly-review/copy-binary-interval-{request,response}.json`.

Jev selected (0.99) scalar binary NUMERIC COPY output by checked direct
base-10000 group rendering, without constructing BigInts or powers of ten.
Preserve exact frame-length/sign/scale/digit validation order, special values
that return before scale/digit validation, decimal truncation toward zero,
fixed display scale and suppression of negative zero. Compute the output size
before admission, check interruption during input and output traversals, and
retain the output lease. Truncation/parity (0.69), validation order (0.63),
cancellation (0.56) and ownership (0.33) require focused source checks and
probes. Array conversion and malformed diagnostic scratch remain pending;
probes are unexecuted. Receipt:
`target/assembly-review/copy-binary-numeric-{request,response}.json`.

Jev selected (1.00) two-pass binary VECTOR COPY decoding: preserve header,
dimension, reserved-field, length and finite-component validation order, and
render each f32 with the existing Rust `Display` spelling in checked stack
scratch. Compute and admit the exact bracket/comma/output size before replay,
check interruption in both passes, and retain the output lease. Validation
(0.87), cancellation (0.62), display parity (0.35) and ownership (0.31) require
focused source checks and probes. Formatter allocation evidence is specific to
the inspected Rust toolchain. Other codecs and diagnostics remain pending;
probes are unexecuted. Receipt:
`target/assembly-review/copy-binary-vector-{request,response}.json`.

Jev selected (0.84) an explicitly partial controlled JSON parser foundation:
validate UTF-8 first in checked chunks, parse the complete binary JSON document
through a checked reader, and couple its `serde_json::Value` to the existing
serialized-decode reservation through the actual caller. JSON OID 114 keeps its
existing generic invalid-binary diagnostic; JSONB remains unchanged. The
existing 192× reservation is a documented estimate whose complete peak proof
for pinned serde/Rust, duplicate replacement, map/Vec growth and overlapping
scratch is still pending. Reader checks do not bound post-read UTF-8 validation,
BTree key comparisons or recursive Value drop. Existing output serialization
and its pre-admission/cancellation are also pending; this is not general JSON
resource qualification. Tests are authored and unexecuted. Receipt:
`target/assembly-review/json-parser-foundation-{request,response}.json`.
The new checked UTF-8 pass and parser admission may report cancellation or a
resource limit before the old unchecked parser would have reported a later
syntax error; invalid UTF-8 is still recognized before parser admission. The
binary JSON caller drops a serde error before releasing its reservation, then
emits the same generic invalid-binary diagnostic as before.

The separately reviewed compact `serde_json::Value` writer is the selected
binary JSON output handoff: keep the input Value and its reservation alive
through serialization, then move the returned String and its reservation into
the already-admitted row before infallibly absorbing that same-tracker lease.
It preserves compact Value spelling and adds checked output scans/growth; it
does not qualify the parser estimate, BTree comparisons, whole-string parser
validation or recursive input Value drop. Output handoff probes are authored and
unexecuted. Receipt: `target/assembly-review/json-compact-writer-{request,response}.json`.

Jev selected authoritative lazy virtual-schema descriptors (1.00) to support
controlled relation resolution without allocating entire virtual column vectors
for existence checks. Keep every existing name match and branch order as the
single source of truth; represent the static-field catalog explicitly, and keep
`schema()` output and Unicode-trim/ASCII-case behavior unchanged. Dispatcher
parity (0.65) and unrelated callers (0.59) require source and differential
probes. This descriptor step alone does not qualify controlled identifier
parsing, name normalization, diagnostics or relation lookup; those remain
pending. Probes are unexecuted. Receipt:
`target/assembly-review/copy-virtual-schema-{request,response}.json`.

## 2026-11-09: Recreated published targets under REPEATABLE READ

READ COMMITTED may drop a published table, recreate its name in the same
transaction, and COPY into the replacement. The replacement must have a new
nonzero RowSchema identity in the private storage overlay. Rollback restores
the original table; commit preserves the replacement when deferred cleanup
later reclaims the retired physical relation. A captured statement reader or
cursor retains its original row descriptor and native snapshot.

Private DROP unlinks the name-owned metadata and keys in its storage overlay;
physical relation-ID data stays under deferred reader-epoch cleanup. Cleanup
compares its captured retired ID with the current descriptor and never removes
a replacement's name-owned state. Delayed committed-batch maintenance carries
the ID used to encode its rows, rechecks fresh published identity under the
catalog and ordered collection gates, and skips all hash, metadata, debt and
source-rollup effects when that owner has retired.

COPY into that same-name replacement under REPEATABLE READ is deliberately
pending. Reject it before CopyInResponse with SQLSTATE `0A000` and the message
`unsupported feature: COPY into a recreated published target is not supported under REPEATABLE READ`.
The error leaves the explicit wire transaction failed; ROLLBACK restores the
published original. Do not accept input, consume a sequence value, or fall back
to a published descriptor for this case. Newly created transaction-owned names
and unchanged published targets retain their existing supported behavior.

The retained RR snapshot can contain legacy name-scoped `doc_prefix` rows from
the original relation while a later command uses the replacement's current
descriptor. A physical ID on the replacement alone cannot establish ownership
of those old name-scoped bytes. The next Cassie-side increment must apply one
shared relation-identity read fence to point, ordinary/ordered, full-text and
time-series legacy fallbacks, and qualify staged tombstones and retained
snapshots across replacement, commit and rollback before removing this punt.
This is a Cassie authority/integration gap, not evidence that Midge 0.5.2 lacks
read-your-own-writes or retained snapshots. Its published transaction scan
merges staged tombstones and its snapshots retain old bytes as documented.

Jev selected this explicit boundary with probability 0.99. Receipt:
`target/assembly-review/jev-copy-rr-boundary-{request,response}.json` in the
consolidated worktree. The new regression and the RC, captured-reader and
stale-maintenance probes remain unexecuted until the coherent bundle gate.


## Acknowledged COPY batches and ancillary maintenance (v0.5.0)

The current [buffered write contract](sql-replayable-transaction-contract.md)
applies to idle and transactional COPY. Cassie acknowledges idle COPY without
the explicit durability flush described in this v0.5.0 record. The
acknowledgement can precede the durable frontier, so a recovered projection may
need replay from retained source data.

The [selected post-commit correction](https://github.com/cntryl/cassie/issues/1113#issuecomment-6879905302) applies the existing SQL DML finishing contract to idle COPY. A known-successful source write report supplies the affected count and data epoch. Cassie must account for that known logical commit, publish its runtime epoch and invalidate stale in-memory cardinality hints for the same captured relation identity before fallible maintenance; the publication/owner guard spans checking the actual storage descriptor’s relation ID against the acknowledged report and clearing its hint. Catalog OIDs are not a substitute for that storage identity, and a retired owner cannot clear hints belonging to a same-name replacement. Because COPY retains its buffered write options, its mandatory flush of the canonical COPY target’s owning database data family, through the existing published Midge `flush_cf` path, remains a barrier before guarded best-effort statistics, projection or rollup finishing and before returning the COPY affected count. Flush errors retain their native classification and quarantine behavior; a logical commit alone does not establish a durable local ACK. After the barrier succeeds, unavailable ancillary maintenance is diagnostic state, not authority to replay the committed batch. Source-generation and maintenance-debt barriers remain in force. Explicit-transaction COPY continues to stage under its transaction owner with the existing write options.

Failures before an acknowledged source report retain their typed classification. A native unknown outcome still quarantines the instance; ancillary maintenance cannot clear that latch or turn an unknown outcome into success. This contract does not authorize automatic retries or string-based commit classification.

The diagnostic default-native probe on `7efce8ef76da48aeb336a5174e6d09f134c4b73f` observed a statistics error after COPY rows 80,000–84,999 had all committed: authoritative PK/value SHA-256 matched the full 85,000-row requested prefix, but runtime epoch and catalog hints remained at the preceding 80,000-row state. Memory-mode flush is a no-op, so this probe establishes logical publication, not local durable acknowledgment. Its cache-disabled telemetry is evidence of that defect, not a warm-cache correctness witness. The [durability calibration](https://github.com/cntryl/cassie/issues/1113#issuecomment-6880028872) preserves the mandatory COPY flush before optional derived finishing. Implementation and executable qualification of the correction are tracked in the [release qualification record](v0.5-release-qualification.md).
