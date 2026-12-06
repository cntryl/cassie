# JSONB relational key qualification

This note records the selected JSONB relational-key cases executed in merged
[PR #1184](https://github.com/cntryl/cassie/pull/1184), final head
`161a56371bb2229996a60b2ac5eccfb309ccce7c`, merge commit
`a10ba322d77047380872f0992b51d1e6ed7a6f2a`. The full local gate passed with
10,488 tests passed, 0 failed and 12 ignored; strict full pedantic Clippy,
formatting and all 472 touched-test policies passed. Both optional hosted backend
test attempts were canceled at their 20-minute limit, so hosted backend tests are
not claimed as passed. This evidence qualifies only the selected private
relational-key behavior; it is not blanket JSONB or relational-profile promotion.

The selected JSONB contract is recorded in the
[Type Contract](type-contract.md#selected-jsonb-contract-2026-10-24). Broader
v0.2 feature-owner qualification is tracked by
[#1742](https://github.com/cntryl/cassie/issues/1742).

## Selected behavior

Only a declared JSONB value, or a declared JSONB array element, selects the new
key. SQL TEXT and the established general JSON carrier keep their existing
identities. SQL NULL remains a SQL null key; JSON document null is a non-NULL
JSONB value. Invalid declared documents return typed errors.

JSONB keys compare exact normalized decimal values, including equivalent scale
and exponent spellings and signed zero. The root empty array precedes root
scalars. Nested values follow null, string, number, boolean, array, object order;
array length precedes elements, and object field count precedes canonical
length/byte-ordered field traversal. Field names themselves compare by bytes.
SQL JSONB arrays compare ordered elements before dimensions and lower bounds,
with SQL NULL array slots distinct from document-null slots.

## Private implementation boundary

`types/semantic/jsonb.rs` builds a flat immutable token key behind an Arc.
Numeric tokens retain the existing normalized `NumericKey` identity alongside
sparse decimal digits and weight. Construction validates existing numeric format
bounds and checks cancellation between coefficient chunks; it never expands a
short exponent token into a dense power of ten. Comparisons and hashes allocate
no workspace. Canonical object sorting checks interruption too.

Parse, coefficient, directory, string, and Arc backing are admitted before
allocation. Each document key and SQL-array directory retains its own narrow
memory reservation through the last key alias. Neither retains request deadline
or cancellation state. Error paths release partial keys. This changes no public
Value representation, persisted index encoding, row bytes, catalog layout,
storage engine, dependency version, or physical join selection.

Private declared-type metadata reaches scan, VALUES, projection, aggregate and
window rows. The selected callers use the same fallible key construction for
sort, grouping, DISTINCT, set operators, aggregate DISTINCT/local ordering and
window partitions/peers/order. Recursive UNION borrows its declared output fields
when keying plain retained CTE rows. Bound JSONB equality continues through its
qualified scalar join fallback; the primitive equality extractor does not promote
JSONB to hash or merge joins.

## Executed evidence

- [SQL relational cases](../crates/cassie-e2e/tests/sql_queries/ordering/jsonb_semantic_keys.rs):
  exact order/grouping, DISTINCT, sets, computed/stored/aggregate/window metadata,
  recursive UNION, lateral outer columns, aggregate DISTINCT, scalar-fallback join comparisons and native SQL arrays.
- [Wire formats](../crates/cassie-e2e/tests/pgwire_extended/types/json/semantic_keys.rs): JSONB
  parameter OIDs, text/binary input, DISTINCT identity and result OID/format.
- [Native document keys](../crates/cassie-engine/src/types/semantic/jsonb_tests.rs): exact Eq/Hash/Ord,
  signed decimal weights, measured admission boundary, cancellation after actual
  token work, last-clone lifetime and late numeric-error cleanup.
- [Decorated UNION ALL keys](../crates/cassie-engine/src/executor/execution/source_rows/jsonb_key_tests.rs)
  and [outer-column projection ownership](../crates/cassie-engine/src/executor/execution/jsonb_projection_tests.rs):
  measured admission boundaries, last-row ownership and late-error cleanup.
- [Typed carrier cases](../crates/cassie-engine/src/executor/semantic/tests.rs): TEXT contrast,
  SQL/document NULL, native/legacy/text SQL-array carriers, lower bounds and
  late-element-error cleanup.

Pinned PostgreSQL 18.6 witnesses and bounded Jev request/response records are
retained in ignored `target/v020-evidence/jsonb-semantic-keys/`. Jev selected the
private-key shape and raised metadata and ownership leads; the added native and
end-to-end regressions are included in PR #1184's passed full local suite. These
results close those focused source-review questions with executable evidence,
not Jev probability alone.

## Remaining acceptance cells

PR #1184 qualified the selected transient relational-key cases. The broader
JSON/JSONB operator issue #809 was closed separately by PR #1196; neither merge
establishes every advertised relational shape. JSONB-valued recursive SEARCH/CYCLE
lineage and persisted JSONB-index comparison are not established by these tests.
[#1742](https://github.com/cntryl/cassie/issues/1742) owns the current v0.2
profile review: qualify those cases if they are in the selected read-model
contract, or record a deterministic exclusion and focused follow-up if needed.
The related numeric producer boundary is documented in the
[executed producer qualification](jsonb-numeric-producer-qualification.md).
