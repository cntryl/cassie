# Test organization and inventory

Every test under `tests/` belongs to an existing Cargo suite and a focused behavior module. Use the observable contract to choose its directory. Keep issue numbers, PostgreSQL versions, authoring waves and completion status in inventory metadata and test comments.

This inventory covers the committed `tests/` tree, shared support, external-client fixtures, corpus data and the Python differential harness. PostgreSQL 19 is a comparison oracle for selected in-scope behavior; the harness and test names do not imply a full PostgreSQL parity goal. Unit tests in `src/` and benchmark definitions in `benches/` are outside this inventory.

The owner counts and issue mappings below were last reconciled on 2026-10-15
under the former full-parity program. They are test-traceability snapshots, not
the live backlog or current release scope. Read current issue state from GitHub
and current product scope from the [Product Roadmap](../product-roadmap.md).

## Start here

| Record | Contents |
| --- | --- |
| [Summary and owner index](summary.md) | Current counts, every owner page, Cargo registrations, files over their size limit |
| [Every existing file](files.md) | Current file, role, size, test count, registered suites, selected destinations and migration action |
| [Reconciled backfill tests](planned-tests.md) | Each inventory name, issue, current assertion source when present, and separate authoring/execution status; missing source paths link to their owner issue |
| [Machine-readable inventory](inventory.json) | Every existing declaration, source location, full registered test identities and selected placement, plus every reconciled backfill item |
| [Editable backfill list](planned-tests.json) | The editable issue-to-assertion ledger |
| [Owner assertion anchors](owner-assertions.md) | Representative test links from the 2026-10-15 owner snapshot |
| [Organization validation](validation.md) | Checks run for this pass, observed prerequisite failures and incomplete gates |

The per-owner pages linked from the summary contain a row for every existing test. Each row names both its current file and its selected destination file. The file inventory also accounts for files without test bodies.

Counts refer to test declarations. A declaration can exercise several SQL cases; this census does not expand every table-driven assertion into a separate case.

## Where a test goes

A test that needs only one crate's public API lives in that crate, under `crates/<crate>/tests/behavior/`, or beside the code when it needs private items. A test that needs a running engine or the wire protocol lives in `crates/cassie-e2e/tests/`, in one of these suites:

| Suite | Contract under test | Directories it loads |
| --- | --- | --- |
| `sql_queries` | Query results, planning and execution | `sql_queries`, `executor`, `planner_controls`, `query_scan_controls`, `relational_qualification`, `sql_*` query topics, `null_safe_predicates`, `temporal_predicate_literals` |
| `sql_mutations` | Mutations, RETURNING, conflicts, constraints on write | `sql_mutations`, `constraint_ingress`, `expression_index_upsert`, `json_writes` |
| `sql_grammar` | Parsing and SQL grammar, in process and on the wire | `parser_types`, `sql_grammar`, grammar leaves of `pgwire_extended` |
| `types` | Composite, domain, enum and other type behavior | `types`, `composite_types`, `domain_models`, `domain_types`, `enum_types` |
| `pgwire` | Wire protocol, codecs, sessions and SQLSTATE | `pgwire`, `pgwire_core`, `pgwire_extended` |
| `catalog_security` | Catalogs, roles and permissions | `catalog_security`, catalog leaves of `pgwire_extended` |
| `compatibility` | Cross-session lifecycle, clients and extensions | `compatibility` |
| `storage_indexes` | Storage, indexes, columnar paths and recovery | `storage_indexes`, `analytics`, `columnar_surface`, `time_series_float_partitions` |
| `graph` | Graph queries and types | `graph_*` |
| `search` | Full-text and vector search | `search`, `vector_embeddings` |
| `server` | REST, metrics and server behavior | `server`, `rest`, `metrics` |
| `bench_diagnostics` | Benchmark fixtures and diagnostics | `bench_diagnostics`, `bench_operations` |
| `configuration_isolated` | Tests that change process-wide configuration | `configuration_isolated` |
| `native_wal_background` | Background WAL behavior, in its own process | `native_wal_background` |
| `everyday_queries` | The local check that `ci.yml` does not run | `everyday_queries` |

Add to an existing suite. Add a new one only when the tests need their own process. A regression test for an issue goes next to the related tests, or in the suite's `issues/` directory, and carries `/// Refs #N`.

`layout-decisions.json` records the reviewed physical location of each test file.

## Naming and file size

- Use behavior names for directories and files, such as `subqueries/cardinality.rs`.
- Give new tests `should_` names and Arrange/Act/Assert sections. Keep existing names when moving tests.
- Keep Rust leaves and support files below 1,000 lines; flat suite files may grow to 12,000. The summary lists the files over their limit.
- Put reusable setup in `tests/support/`.

## Preserve these boundaries during cleanup

1. Some tests run themselves again in a child process by exact name. Update that string when such a test moves.
2. Keep test attributes, assertions, storage mode and process isolation unchanged in a file move.
3. Keep external-client projects, Python harness and corpus paths intact until their callers change with them.
4. An authored or registered test is not a demonstrated failure or pass.

### Fixture lifetime

Shared fixture paths belong to a directory for the test process under the
Cassie e2e fixture namespace. On Unix, the namespace is private to the effective
user, so users sharing a temporary directory can each run the suite. Each run
holds the lock on its UUID-bearing ownership marker until it exits. The next
sweep can remove a run that is at least six hours old after matching the marker
and acquiring its lock. Storage fixtures use child paths so the ownership marker
stays outside the Midge store.

REST network fixtures bind the loopback listener before publishing its address
and transfer the same socket to the server. The address-based production
entry points and these bound listeners use the same REST accept loop and
validate authentication and transport against the bound address.

## Regenerate or check the inventory

The generator uses Rust syntax trees and Cargo metadata. It follows `mod`, `#[path]` and literal `include!` registrations. It includes `#[ignore]` declarations, does not evaluate `cfg`, and does not execute tests or infer their results. Macro-generated test cases and runtime-discovered counts need their owning runner's listing.

```sh
python3.12 -m venv target/test-inventory-tools312
target/test-inventory-tools312/bin/python -m pip install -r tools/test_inventory_requirements.txt
target/test-inventory-tools312/bin/python tools/test_inventory.py
target/test-inventory-tools312/bin/python tools/test_inventory.py --check
```

Edit `planned-tests.json` for assertion links or `layout-decisions.json` for reviewed locations, then regenerate. Generated pages contain no runtime pass/fail evidence. The generator removes stale generated owner pages and preserves this hand-maintained guide.
