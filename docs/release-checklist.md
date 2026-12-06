# Release Checklist

Use this checklist before approving a Cassie release.

Normal push and pull-request workflows are enabled. Release publication
requires explicit authorization.

## Build and Test

1. Required local unit, integration, compatibility, browser, and benchmark suites completed
   against the exact release commit.
2. Read back required hosted checks on the exact release commit and record
   actual outcomes, including any unavailable evidence.
3. No unresolved critical or high-severity regressions remain.

## Documentation

1. [Documentation Index](README.md) links are valid.
2. SQL, pgwire, REST, Admin UI, and operational behavior changes are documented.
3. Migration notes identify any wire, snapshot, storage-layout, or derived-state compatibility impact.
4. The supported client and deployment profiles were validated against the release commit.

## Operations Readiness

1. The [production evidence ledger](https://github.com/cntryl/cassie/issues/849)
   links the immutable revision and image, the qualified relational profile and
   complete native workload and capacity artifacts.
2. [Cross-Architecture Release Rehearsal](cross-architecture-rehearsal.md)
   retains separate native Linux amd64 and arm64 evidence. Exercise
   [Snapshot and Restore](snapshot-restore.md) and rollback on the release images.
3. Alerts, diagnostics, capacity limits, and recovery guidance match the release.
4. The exact Cargo lockfile, Midge version, container digest, and generated Admin UI are retained.

## Sign-off

1. Engineering sign-off.
2. Operations sign-off.
3. Security sign-off for authentication, authorization, TLS, or policy changes.

## Publish

These steps remain blocked until the user explicitly authorizes workflow execution. The current
repository permission readback reports Actions enabled, but that setting does not override the
no-dispatch instruction.

1. Dispatch the `Release` workflow from `main` only. Its called `Containers` workflow reads the
   release SemVer from the `cassie` package in Cargo metadata and refuses to continue if the
   corresponding `v<semver>` repository tag already exists.
2. Confirm the called `Containers` workflow published the multi-architecture
   `ghcr.io/cntryl/cassie:<semver>` manifest. That tag is immutable: publishing different image
   content under the same SemVer fails.
3. Confirm the workflow created the annotated `v<semver>` repository tag only after the container
   manifest succeeded. A failed container build does not tag the source commit.
4. For rollback, deploy the previous immutable SemVer image. Do not move or replace an existing
   image or repository version tag.

Use the standalone `Containers` workflow for prerelease branch images. It publishes their
SemVer prerelease without creating repository release tags.
