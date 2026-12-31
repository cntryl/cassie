# Ordered scratch on Sqrzl S3

[Issue #1674](https://github.com/cntryl/cassie/issues/1674) tracks the native
cloud adapter separately from the [local pgwire spill route](pgwire-transaction-contract.md#local-paged-order-by-spill).
The filesystem simulator has its own regression in
`crates/cassie-storage/src/adapter/ordered_scratch_tests/cloud.rs`.

Run the network probe only against a disposable instance of the pinned emulator.
The example uses `sqrzl-s3` through Cassie's normal storage configuration, with
the published Midge 0.11.10 cloud provider. It creates a random bucket and prefix
and checks the bucket is empty before it starts. Its temporary local caches are
independent. The example does not run during Cargo tests, including all-feature
tests. An explicit invocation fails if the endpoint is unavailable or the
evidence is incomplete.

## Hosted Linux ARM64

Dispatch **Bench Tiers 1–3** from `main` with `tier=tier2`,
`profile=full`, and `owner=tier2_subsystem_storage`. The storage owner runs
the explicit example after its ordinary measurements. The probe uses the
Linux ARM64 manifest of the pinned image and a disposable provider bound to
an ephemeral loopback port.

The `networked-scratch-1674` artifact directory contains the exact source
revision, image identities, command outcome, and the example's allowlisted
JSON lines. Inventory entries retain the original content digests and use
SHA-256 digests of their keys to correlate records across observations.
Verification requires a successful process exit and the complete sequence
of records through `verified`. A partial run retains the safely decoded
prefix and its failure stage.

## Standalone probe

Start the emulator using the locally installed image.

```sh
docker run --rm --pull=never --name cassie-scratch-sqrzl -p 127.0.0.1:9000:9000 ghcr.io/sqrzl/sqrzl-emulator@sha256:559bf87a48e47823830f1569267f21e3350d89d9a6001e829005a0bee9a171a1
```

Once the emulator is ready, use a second shell. Set `SQRZL_SECRET_ACCESS_KEY`
to the [documented development key](environment-variables.md#valid-storage-providers)
for Midge's bucket setup helper. Cassie's adapter uses its built-in Sqrzl
settings. To use another mapped port, set `CASSIE_STORAGE_ENDPOINT` to its plain
HTTP loopback socket, such as `http://127.0.0.1:19000`. The adapter validates
the address before the setup helper sends any request.

```sh
cargo run --locked -p cassie-storage --features sqrzl-scratch-probe --example sqrzl_scratch
```

Retain the source revision, emulator digest, command, exit status and JSON
lines. After the probe exits, stop the disposable emulator with
`docker stop cassie-scratch-sqrzl`. The isolated emulator owns the test
bucket for its lifetime.

The probe acknowledges a row under cloud-async durability, waits for its
cloud WAL frontier, drains uploads, closes the writer and reopens the store.
The Midge HTTP observation target records only method, status, body byte
counts and transport outcome. Setup, inventory reads, native scratch work,
shutdown and recovery occupy separate windows. The setup and recovery controls
require positive provider traffic. The zero-request checks cover staging and
draining separately. The intervening live inventory permits successful reads,
including any simultaneous provider reads, and rejects writes. A changed lease
or incomplete inventory invalidates the run.

The example verifies each key and payload of 256 records, including equal-key
insertion order, with 14 KiB of scratch memory and 128 KiB of disk. The live
owner's run bytes must match the local spill charge. Both must return to zero
after drain. WAL appends, durable frontiers, WAL bytes and metadata publication
counts must match across the three observations. The independent Midge provider
client checks the complete object map and SHA-256 digests, including the lease.
A new local cache must recover exactly the original row. The final `verified`
record appears only after all checks pass.

This is an adapter-level observation of live disk usage. Cumulative physical
scratch I/O and cloud pgwire execution require separate evidence. The example
also checks that the adapter still refuses the local-only pgwire scratch entry
point on cloud storage.
