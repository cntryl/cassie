# JSONB numeric producer boundary qualification

This note records numeric producer boundary cases executed in merged
[PR #1184](https://github.com/cntryl/cassie/pull/1184), final head
`161a56371bb2229996a60b2ac5eccfb309ccce7c`, merge commit
`a10ba322d77047380872f0992b51d1e6ed7a6f2a`. The full local gate passed with
10,488 tests passed, 0 failed and 12 ignored, plus strict pedantic Clippy,
formatting and all 472 touched-test policies. Optional hosted backend tests were
canceled at their 20-minute limit and are not claimed as passed. The related
[selected relational semantic-key cases](jsonb-semantic-key-qualification.md)
were executed on the same head.

The existing numeric format permits 131072 integer digits, display scale up to
16383, and exponent magnitude up to 1073741823. Leading coefficient zeroes do not
consume integer weight. PostgreSQL 18.6 accepts `0.01e131073` and rejects
`0.01e131074` with `22003`. Zero is exempt from integer-weight growth, but keeps
its display-scale and exponent limits: `0e1073741823` renders `0`, while the next
exponent and `0.00e-16382` overflow.

A private borrowed decimal-shape helper counts significant digits without an
allocation. Generic NUMERIC input validates grammar first, then checks this shape
before constructing the new decimal coefficient or a power of ten. SQL radix,
separator, typmod and display-scale behavior remain on their existing paths.
JSONB output-size estimation and private semantic-key normalization share the
same format checks. Canonical byte bounds account for scale, the integer zero,
negative nonzero values and the decimal point without expanding an exponent.

The output estimator validates local JSON numeric-token grammar. A suffix such
as `1e131072x` therefore remains `22P02`; a valid token outside the format reports
`22003` before requesting expanded-output memory. This remains a sequential
private size estimator, not a second whole-document parser. Existing canonical
JSON parsing and compound malformed-document error phases are unchanged.

The regression modules below ran in PR #1184 final-head `cargo test --locked --no-fail-fast`:

- [NUMERIC input](../crates/cassie-engine/src/types/numeric_validation_tests.rs) and
  [JSONB size/canonical boundaries](../crates/cassie-engine/src/types/jsonb_numeric_tests.rs), including
  a 24-case PostgreSQL spelling corpus across sign, zero, scale and weight.
- [Actual construction admission](../crates/cassie-engine/src/executor/json_construction/numeric_boundary_tests.rs):
  measured just-at/just-below output admission and true format errors before an
  output reservation, through the shared bound/reserve/encode/finish path.
- [SQL values](../crates/cassie-e2e/tests/sql_queries/types/numeric/jsonb_numeric_boundaries.rs)
  and [wire errors/recovery](../crates/cassie-e2e/tests/pgwire_extended/types/json/numeric_weight_boundaries.rs).

Ignored evidence lives in `target/v020-evidence/jsonb-numeric-producer/`.
Jev selected the shared borrowed shape and the existing-contract interpretation
with probability 1.00. Its focused review assigned range risk 0.33 and an
under-bound candidate 0.32; the independent 24-case pinned spelling corpus and
corresponding native probes were added in response. These model reviews were leads; the PR #1184 local gate provides the executed
runtime evidence. The broader v0.2 relational profile remains open under
[#1742](https://github.com/cntryl/cassie/issues/1742), which will retain exact
support boundaries and any additional focused follow-ups.
