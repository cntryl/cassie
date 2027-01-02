# Cassie

Single-node read-model database and query engine for CQRS and event-sourced systems. Projectors maintain durable projections from an external event stream; applications use the PostgreSQL wire interface and documented Cassie SQL/client contract. Embedded storage uses `cntryl-midge` directly as the only storage layer. Cassie is not a full PostgreSQL server or a distributed database. See `docs/product-roadmap.md` for canonical product scope and release order.

## Quick Start

```sh
cargo build --locked --bin cassie
cargo test --locked
cargo bench --locked
cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic
cargo fmt --all -- --check
```

## Architecture

| Directory | Purpose |
|-----------|---------|
| `crates/cassie-core/` | Shared value types, catalog declarations, cancellation, deadlines, and memory reservations |
| `crates/cassie-sql/` | Lexer, parser, AST, and syntax diagnostics |
| `crates/cassie-search/` | Full-text query compilation and matching, tokenization, BM25, and inverted indexes |
| `crates/cassie-vector/` | Vector distance metrics, HNSW, IVFFlat, and vector index types |
| `crates/cassie-embeddings/` | Embedding providers and their request controls |
| `crates/cassie-storage/` | Concrete Midge adapter, key and row codecs, native transactions, and snapshots |
| `crates/cassie-engine/` | Sessions, catalog, SQL binding, planning, execution, hybrid selection, and runtime |
| `crates/cassie-server/` | Package and binary `cassie`, PostgreSQL wire transport, REST, and server examples |
| `crates/cassie-e2e/` | Integration tests, shared fixtures, and the tiered benchmark harness |

## File Organization

Small, well-organized files are a core architecture requirement. Future feature work must keep modules focused so changes stay surgical.

- Put new code in the smallest domain-specific module that fits the behavior.
- Keep source, benchmark, and test-support files under 1,000 lines. Flat integration suite files under `crates/cassie-e2e/tests/*.rs` may grow to 12,000 lines when their tests remain separated into focused named modules.
- Do not add substantial feature work to files over their limit unless the same change extracts focused code or fixtures from that file.
- Keep tests grouped by subsystem. Do not add new broad coverage to catch-all integration files when a subsystem-specific test file exists.
- Put reusable fixtures, builders, mock servers, environment guards, failpoint locks, and shared assertions in focused `crates/cassie-e2e/tests/support/*.rs` modules.
- Prefer refactors that reduce oversized files before adding more behavior to them.
- Use this audit when planning large work:

```sh
find crates -type f -name '*.rs' -print0 | xargs -0 wc -l | sort -nr | head -40
```

## Testing

- Correctness tests use the smallest fixture that proves the invariant. Throughput,
  scaling, saturation, and endurance workloads belong in `crates/cassie-e2e/benches/`, using the
  existing stress tiers. Do not add performance timing assertions to correctness tests.
- Resource tests lower configured limits and exercise just-below/just-above cases.
  Cancellation and concurrency tests synchronize at the relevant execution boundary;
  do not seed large inputs or sleep to win a scheduling race. Deadlines remain hang guards.
- Start network fixtures with an owned, bound listener instead of a fixed startup sleep.
  Use `Cassie::new_in_memory_with_config` for ephemeral SQL/protocol fixtures;
  do not mutate process-wide storage environment variables to select their mode.
  Keep restart/persistence tests on local storage and retain their actual recovery assertions.
- Use Midge memory mode for every Cassie test fixture unless the test exercises disk-backed
  persistence, restart/recovery, or on-disk layout. Keep those cases explicitly local with
  isolated data directories.
- A test that needs only one crate lives in that crate. Tests that need a running engine or the wire protocol live in `crates/cassie-e2e/tests/`, one suite per subsystem: `sql_queries`, `sql_mutations`, `sql_grammar`, `types`, `pgwire`, `compatibility`, `catalog_security`, `graph`, `storage_indexes`, `search`, `server` and `bench_diagnostics`. Add to a suite; do not add one unless the tests need their own process.
- A regression test for an issue goes next to the related tests and carries `/// Refs #N`.
- **Async tests**: use `tokio::runtime::Builder::new_current_thread().enable_all().build()` — never `#[tokio::test]`.
- Benchmark fixtures select `CASSIE_STORAGE_MODE=memory` for ephemeral runs and
  `local` explicitly when restart or persisted-state behavior is under test.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic` is a standing requirement for completed work.
- Fix every pedantic clippy finding in touched code. Do not silence clippy with `#[allow(clippy::...)]`, lint-cap changes, reduced lint levels, or equivalent workarounds.

```sh
# specific split integration tests
cargo test --locked -p cassie-e2e --test sql_queries integration_sql_joins:: -- --nocapture
cargo test --locked -p cassie-e2e --test sql_queries executor_parallel:: -- --nocapture

# single unit test
cargo test --locked should_reuse_cached_plan_arc

# validate test files with cntryl-tools
cntryl-tools validate-tests -f <path>
```

**Local check**, in this order: `cargo build` → the affected tests, new ones first without the fix and then with it → `cargo test --locked -p cassie-e2e --test everyday_queries` → `cargo clippy --workspace --all-targets --all-features -- -D warnings -D clippy::pedantic` → `cargo fmt --all -- --check` → `cntryl-tools validate-tests -f <path>`

**Full test run**: GitHub runs every test suite except `everyday_queries` on every pull request, and that run on the final head decides. A full local `cargo test --locked` is optional. `everyday_queries` stays in the local check because `ci.yml` does not run it.

## Configuration

All config via `CASSIE_*` env vars (see `crates/cassie-engine/src/config.rs`):

| Variable | Default | Notes |
|----------|---------|-------|
| `CASSIE_PGWIRE_LISTEN` | `127.0.0.1:5432` | |
| `CASSIE_REST_LISTEN` | `127.0.0.1:8080` | |
| `CASSIE_REST_TLS_CERT_FILE` | — | PEM certificate chain; pair with the key when Cassie terminates REST TLS |
| `CASSIE_REST_TLS_KEY_FILE` | — | PEM private key; pair with the certificate when Cassie terminates REST TLS |
| `CASSIE_ALLOW_INSECURE_NON_LOOPBACK_LISTEN` | `0` | Set `1` only for a trusted private hop behind a TLS-terminating reverse proxy or load balancer |
| `CASSIE_STORAGE_MODE` | `local` | `memory`, `local`, or `cloud` |
| `CASSIE_STORAGE_PATH` | `./.cassie` | Persistent path used in local mode |
| `CASSIE_STORAGE_WRITER_GENERATION` | Unset | Positive, operator-supplied Midge writer-handoff generation for shared local or cloud storage |
| `CASSIE_STORAGE_WRITER_DRAIN_GRACE_MS` | Midge default (250 ms) | Optional unsigned transaction drain grace; requires a writer generation |
| `CASSIE_STORAGE_PROVIDER` | — | Cloud provider; valid values are documented in `docs/environment-variables.md` |
| `CASSIE_ROOT_PASSWORD` | Required for server startup | Password for the fixed `root` administrative identity |
| `CASSIE_EMBEDDINGS_PROVIDER` | `disabled` | `openai`, `ollama`, `tei`, `openai_compatible`, `voyage`, `cohere`, `local` |
| `CASSIE_QUERY_TIMEOUT_MS` | `30000` | `0` = no deadline |

The administrative username is always `root`; set its password with `CASSIE_ROOT_PASSWORD`.

## Boundaries

- **Midge** is the only storage layer. No second abstraction.
- **PostgreSQL wire protocol** is the primary query interface. REST is secondary and administrative.
- `cntryl-midge` is an external dependency published on crates.io. This workspace uses published version 0.12.1.
- Midge engine source changes remain off the table. Use its published API through Cassie-side adapters; do not edit upstream engine source or introduce another storage layer. Include this boundary in Jev decisions and record exact API blockers instead of inventing capabilities or weakening contracts.

## Benchmarks

Tiered benchmark suite using criterion. Run specific tiers:

```sh
cargo bench --locked -p cassie-e2e --bench tier1_hotpath_row_codec
cargo bench --locked -p cassie-e2e --bench tier2_subsystem_sql_planning
cargo bench --locked -p cassie-e2e --bench tier3_system_query
cargo bench --locked -p cassie-e2e --bench tier4_integration_pgwire
```

Tier config overridable via `BENCH_TIER*` env vars (see `crates/cassie-e2e/benches/support/criterion_config.rs`).

PostgreSQL parity is decided only by `python -m tools.parity` (see
`tools/parity/README.md`): Docker-hosted Cassie against Docker-hosted
PostgreSQL 19.0 in equally limited containers, checking the SQL corpus and the
14 workload queries, then timing those queries on a 2 vCPU, 4 GiB baseline. Report in-process bench numbers as local and
never as parity evidence.

## Containers

Multi-arch image published to `ghcr.io/cntryl/cassie`. The publishing workflow
is configured in `.github/workflows/containers.yml`. GitHub Actions should remain
enabled; normal push and pull-request workflows are authorized. The publishing
workflow builds:
`linux/amd64` and `linux/arm64`, tagged with the `cassie` package SemVer (`main` builds use the stable
version; branch builds add a `-<branch>.<run>` prerelease suffix).

## Versioning

The version is `[package].version` in `crates/cassie-server/Cargo.toml`. The `validate` job in
`.github/workflows/containers.yml` reads it through Cargo metadata and derives the branch prerelease suffix.
The `Release` workflow (`.github/workflows/release.yml`) publishes the stable image and tags the source.
The Rust toolchain is pinned in `rust-toolchain.toml`; keep the `Dockerfile` Rust image tag on the same version.

## Constraints

- All code is Rust, except the `ui/` frontend and `tools/`. Keep `tools/` local-only. The dedicated [PostgreSQL parity workflow](.github/workflows/verify-postgresql-parity.yml) may run `python -m tools.parity` and its focused unit checks. No other workflow, test, benchmark, example or build step may call anything in `tools/`. Data a Rust test or benchmark needs is committed as data, not generated by a script at run time.
- Keep Midge as the direct storage layer for V1.
- Do not introduce a second storage abstraction.
- Keep PostgreSQL wire protocol as the primary query interface.
- Keep REST secondary and administrative.

## Commit Authorship

Commits are authored by the human committing them. Commit messages carry no attribution trailers (`Co-Authored-By:`, `Generated-By:`, `Claude-Session:`), and PR and issue bodies carry no AI attribution lines. The `commit-msg` hook in `.githooks/` rejects such trailers; enable it once per clone with `git config core.hooksPath .githooks`.

## Issue and PR Formatting

Create GitHub issues and pull requests as durable engineering records. Use real Markdown newlines; never submit literal `\\n` escape sequences in a body.

### Issues

- Use an explicit title prefix: `Bug:`, `Feature request:`, `Enhancement:`, or `Documentation/readiness:`.
- Set the `Type`, `Priority`, and `Effort` fields and the milestone of every issue. `Type` is `Bug` only for behavior that the docs promise and the code does not deliver; otherwise it is `Feature` or `Task`.
- Keep the hierarchy milestone, then feature, then tasks and bugs as its sub-issues. A feature is about the size of one pull request; split a larger one into tasks.
- Close all open bugs before starting feature work.
- Do not label an issue `bug`, `enhancement`, or `complexity:*`; the fields hold that. Use only existing labels that add something, such as `documentation`, `duplicate`, and `help wanted` when outside contribution is independently suitable.
- Include these sections: `Type`, `Affected subsystem`, `User/operator impact`, `Current behavior`, `Expected behavior/outcome`, `Deterministic evidence`, `Confidence and support status`, and `Acceptance criteria`.
- Include exact reproduction steps or source-backed evidence with file/test/workflow/benchmark/browser route, commit or baseline, viewport/environment where applicable, and related issue or documentation links.
- For planned capabilities, state explicitly that the capability is absent and not a regression. For blockers, name the dependency, link it, record the next action, and do not claim completion.
- Link individual findings to the audit or tracking issue. Check for duplicate titles/bodies before creating a new issue.

### Pull requests

- Match the linked issue category in the title and use sentence case after the prefix, for example `Enhancement: Add ...` or `Documentation/readiness: Define ...`.
- Apply the matching existing label (`bug`, `enhancement`, or `documentation`; pull requests have no `Type`) and link the issue with `Closes #N`, `Fixes #N`, or `Resolves #N` when the PR completes it.
- Include these sections: `Type`, `Linked issue`, `Summary`, `User/operator impact`, `Current and expected behavior`, `Scope`, `Evidence and support status`, `Validation`, `Acceptance criteria`, and `Status`.
- Record red/green TDD evidence where code changes are made. List the exact validation commands and distinguish passed, running, canceled, and blocked checks; never report a pending check as passed.
- State whether the PR changes runtime behavior, documentation/readiness only, or operational process. Record blockers and the next action when a PR cannot proceed.
- Before merge, verify title, label, issue link, body formatting, acceptance criteria, available checks, and review status. GitHub Actions should remain enabled. Wait for the available required checks on the final PR head and record their actual outcomes; never claim pending, canceled, failed, or unavailable checks passed. Use squash merge for completed slices when merge is requested.

## Agentic Workflow

Agents must work from the current repository source of truth, not from ad hoc architectural judgment.
Use `gh` CLI to read the current GitHub backlog, issue dependencies, PRs, reviews, checks, and repository settings. Follow documented priority and dependency order, using the user request plus `docs/product-roadmap.md`, `docs/production-readiness.md`, `docs/performance-contracts.md`, and subsystem docs. Use Jev at semantic decision gates and for focused review of substantial diffs; skip it when code or tests determine the answer. Treat its judgments as leads and verify them against source, executable evidence, and current GitHub state.

GitHub Actions should be enabled by user direction. Normal push and pull-request workflows are authorized. Use `gh` to verify repository settings and final-head checks, and wait for required checks before merge. Report pending, canceled, failed, and unavailable workflow evidence accurately; never claim it passed.

Do not create, edit, rename, or delete CI, release, or versioning configuration (`.github/workflows/**`, `GitVersion.yml`, and similar) unless the user explicitly asks for that change in the current request. If a fix seems to need one, say so and stop instead of changing it.

### Jev

Jev is TypeSafe's System One model. It returns typed judgments and probabilities; it does not store GitHub issues or prove correctness. Read issue/status data with `gh`, then submit that evidence to Jev for triage, grouping, dependency assessment, implementation review, and adversarial review. Confirm its judgments with source, failing/passing tests, and current GitHub state.

The user delegates remaining questions within the authorized milestone work to Jev. Present concrete, source-backed scope, contract, and implementation options to Jev and use its typed judgment to select the direction without returning routine clarification questions to the user. Record selected contract changes in the active docs or owning issue before implementation. Source, semantic oracles, executable evidence, and permanent product boundaries still determine whether the selected option is implementable and correct.

- Live API documentation: `https://docs.typesafe.ai/api.md` and `https://docs.typesafe.ai/primitives/choice.md`.
- Endpoint: `POST https://api.typesafe.ai/v1/systemone`, with `Authorization: Bearer <key>` and `Content-Type: application/json`.
- Model: `jev-latest`. Credentials are in `~/.config/typesafe/jev.key`; read them privately and never print, log, commit, or include them in request artifacts.
- Request shape: `{"model":"jev-latest","state":{...},"questions":{"question_id":{"type":"choice","instructions":"A precise judgment about the supplied evidence","criteria":{"option":"Meaning of this option","none":"No supported option"}}}}`.
- Use `choice` for competing candidates, `noul` for a yes/no probability, and `score` for an ordered rubric. A `noul` question does not need `criteria`.
- Include exact issue requirements, relevant functions and callers, sibling paths, concrete candidate SQL inputs, and test output. Ask a specific question whose answer changes the next action; avoid generic requests such as “any regression?”.
- Submit independent questions together. Keep request/response evidence under the isolated worktree's ignored `target/` directory.
- An adversarial gap probability at or above 0.30 requires a focused probe. Fix confirmed findings or link the appropriate follow-up issue. Record Jev's question, result, and the action taken in the PR review record.

### Three-role assembly line

Use the project agents in `.codex/agents/`: `coder`, `review`, and `assembler`.
Follow [the assembly-line runbook](docs/agent-assembly-line.md) and use
[the handoff template](.agents/assembly-line/handoff-template.md).

- The coordinator selects a finite batch from live issues and documented
  dependencies, assigns isolated worktrees and exclusive file ownership, and
  decides when the batch is coherent. Default to one coder, one review agent,
  and one assembler. The coordinator is not another compile worker.
- `coder` authors focused regressions before implementation, then hands off
  immutable local commits. Compilation and tests remain deferred. Unexecuted
  tests are not observed RED evidence. Coders never push or open separate PRs.
- `review` uses source-backed Jev questions to identify defects in exact
  base/head/tree snapshots. It verifies leads with source or focused semantic
  probes and returns confirmed defects to the coder. It does not edit production
  code, run the combined Cargo gate, or declare code defect-free.
- `assembler` is the only integration and compilation owner. It collects the
  related changes into one branch and one PR, owns shared registrations and
  inventories, obtains review of the integrated diff, then runs the local check
  once the batch is frozen and opens the PR for GitHub's full test run. Observed
  failures return to their owner; affected checks and reviews repeat against the
  corrected source.
- A changed head or integration resolution invalidates earlier review for the
  affected diff. Record exact source identities and distinguish source-reviewed,
  locally qualified, hosted-green and merged states. Jev never replaces tests.
- User timeboxes apply to the whole line: freeze new scope at the agreed deadline,
  preserve WIP and receipts, stop owned unfinished gates when requested by that
  timebox, and review the actual process/results without relabeling unfinished
  work as complete. Do not create background continuation or new work after a
  timeboxed pilot without the user's direction.

For the current assembly-line workflow, many related worker changes form a
single coherent PR. Use a stack only when explicitly selected for a dependency;
never create a PR per worker or compile each small change separately. Existing
Midge, CI-edit authorization, strict-lint and final-head merge rules still apply.

### Bundling and local validation

Use parallel isolated worktrees for independent coding and one assembler-owned integration branch per selected batch. Bundle related issues when they share implementation context or observable behavior, define each bundle before coding, and collect its changes into a single PR. A child PR may start from its parent branch while the parent is still in review; complete or implement its prerequisites before dependent runtime work. Author focused regressions before each implementation increment, then use source review and Jev for interim validation. By user direction, defer compilation and test execution until substantial changes form a coherent bundle; do not run a separate build or test loop for each small edit. Run the local check for each coherent bundle, open its PR as a draft against the appropriate parent, and perform adversarial review while GitHub runs the full test suite. Several bundles may have open PRs at the same time. Merge in dependency order after final-head checks and review pass. Rebase children as needed, repeat affected validation and review on their final heads, and read back each merged commit and issue closure. Keep build artifacts isolated between worktrees.

Use source, primary semantic references, and focused Jev judgments during iteration; retain authored regressions for the deferred bundle gate. Jev is the interim reviewer and does not replace the final executable checks or establish that code is defect-free. Preserve existing red/green evidence and label newly authored, unexecuted probes accurately. Avoid repeatedly pushing tiny changes just to wait for GitHub workflows. If an issue is already fixed, verify the acceptance criteria locally and close it with evidence instead of opening a standalone PR that changes no runtime behavior. Track test-latency findings through the backlog and preserve required checks. GitHub Actions should remain enabled; use normal PR workflows for final-head hosted validation after the coherent local bundle is ready.

Required loop:

1. Identify the highest-priority requested or documented slice from the available source of truth.
2. Confirm every dependency named by the request, docs, or touched subsystem is complete or already implemented.
3. Follow the requested or documented implementation plan exactly unless repo reality makes a step impossible.
4. Author the regression test first using `should_` names and `// Arrange / Act / Assert`; defer its execution with the rest of the substantial bundle and do not claim an unobserved baseline failure.
5. Make the smallest code change that satisfies the failing test and issue requirements.
6. Refactor only inside the slice scope and without broadening test coverage opportunistically.
7. Update docs, diagnostics, benchmarks, or roadmap references required by the slice.
8. Once substantial changes form a coherent bundle, freeze its source, run the local check from [Testing](#testing) in its order, and open the PR so that GitHub runs the full test suite. Fix observed failures and repeat the affected checks without starting new per-edit compile loops.
9. Treat pedantic clippy findings as defects to fix, not lints to mute. Never add `#[allow(clippy::...)]`, never lower lint levels, and never bypass the requirement by narrowing the clippy invocation.
10. Confirm every acceptance criterion and close-out step is complete.
11. Commit the completed slice with only the files required for that slice when a commit is requested.

Do not start implementation from a later roadmap/readiness item while an earlier documented dependency is still open unless the later item explicitly names that dependency as complete or unnecessary.
Do not reinterpret documented requirements as suggestions; if the plan is wrong, update the doc or issue first so implementation remains mechanical.
When a slice requires an unspecified persistent format, storage-layout migration, public API, or cross-phase decision within the authorized milestone, use the delegated Jev process above to select and document the contract before dependent implementation. Verify every required dependency against current source and executable evidence; a model judgment cannot make an unavailable dependency complete.
