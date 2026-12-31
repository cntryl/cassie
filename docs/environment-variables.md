# Environment Variables

This is the canonical reference for environment variables read by Cassie. Use
the tables here instead of inferring settings from Compose files, tests, or
source code.

## Reading the Tables

- **Unset** means Cassie does not supply a value.
- Boolean settings accept `1`, `true`, `yes`, or `on` for true and `0`, `false`,
  `no`, or `off` for false, case-insensitively.
- Byte values are base-10 integer byte counts.
- Provider-specific embedding settings are read only when their provider is
  selected with `CASSIE_EMBEDDINGS_PROVIDER`.
- Never put passwords or provider API keys directly in committed Compose files.

## Listeners, TLS, and Browser Security

| Variable | Allowed value | Default | Purpose |
| --- | --- | --- | --- |
| `CASSIE_PGWIRE_LISTEN` | Socket address | `127.0.0.1:5432` | PostgreSQL wire listener. |
| `CASSIE_REST_LISTEN` | Socket address | `127.0.0.1:8080` | Administrative REST and Admin UI listener. |
| `CASSIE_PGWIRE_TLS_CERT_FILE` | PEM certificate-chain path | Unset | Pgwire TLS certificate chain. Must be paired with `CASSIE_PGWIRE_TLS_KEY_FILE`. |
| `CASSIE_PGWIRE_TLS_KEY_FILE` | PEM private-key path | Unset | Pgwire TLS private key. Must be paired with `CASSIE_PGWIRE_TLS_CERT_FILE`. |
| `CASSIE_PGWIRE_TLS_CERT_PEM` | PEM certificate-chain value | Unset | Pgwire TLS certificate chain supplied directly. Do not mix with file paths. |
| `CASSIE_PGWIRE_TLS_KEY_PEM` | PEM private-key value | Unset | Pgwire TLS private key supplied directly. Do not mix with file paths. |
| `CASSIE_PGWIRE_TLS_ACM_CERT_ARN` | ACM certificate ARN | Unset | Exports a pgwire identity using the task's AWS credentials. Do not mix with file or PEM values. |
| `CASSIE_PGWIRE_TLS_REFRESH_INTERVAL_MS` | Positive integer milliseconds | `30000` | Background interval for file and ACM refreshes. Full handshakes can detect file changes earlier. |
| `CASSIE_PGWIRE_AWS_IAM_TRUST_FILE` | JSON file path | Unset | Enables the AWS IAM pgwire selector when TLS and a root password are configured. See [AWS IAM workload authentication](pgwire-iam-authentication.md). |
| `CASSIE_PGWIRE_WORKLOAD_TRUST_FILE` | JSON file path | Unset | Enables the AWS, Azure, Google Cloud, and Kubernetes pgwire workload selector when TLS and a root password are configured. Choose file-based or flat trust per server. See [pgwire workload authentication](pgwire-iam-authentication.md). |
| `CASSIE_PGWIRE_AWS_IAM_ACCOUNT_ID` | 12-digit account ID | Unset | Flat AWS trust. Set with the AWS issuer and audience. |
| `CASSIE_PGWIRE_AWS_IAM_ISSUER` | AWS account token issuer HTTPS URL | Unset | Flat AWS trust. |
| `CASSIE_PGWIRE_AWS_IAM_AUDIENCE` | Audience string | Unset | Flat AWS trust. |
| `CASSIE_PGWIRE_AWS_IAM_ALGORITHMS` | Comma-separated `RS256`, `ES384`, or both | `RS256,ES384` | Allowed flat AWS signing algorithms. |
| `CASSIE_PGWIRE_AWS_IAM_MAX_TOKEN_LIFETIME_SECONDS` | Integer from 60 to 3600 | `300` | Maximum flat AWS token lifetime in seconds. |
| `CASSIE_PGWIRE_AZURE_TENANT_ID` | Microsoft Entra tenant GUID | Unset | Flat Azure trust. Set with the Azure audience. |
| `CASSIE_PGWIRE_AZURE_AUDIENCE` | Audience string | Unset | Flat Azure trust. |
| `CASSIE_PGWIRE_AZURE_TOKEN_VERSION` | `1.0` or `2.0` | `2.0` | Microsoft Entra access-token version for flat Azure trust. |
| `CASSIE_PGWIRE_GOOGLE_AUDIENCE` | Audience string | Unset | Enables flat Google Cloud service-account ID token trust. |
| `CASSIE_REST_TLS_CERT_FILE` | PEM certificate-chain path | Unset | REST TLS certificate chain. Must be paired with `CASSIE_REST_TLS_KEY_FILE`. |
| `CASSIE_REST_TLS_KEY_FILE` | PEM private-key path | Unset | REST TLS private key. Must be paired with `CASSIE_REST_TLS_CERT_FILE`. |
| `CASSIE_REST_TLS_CERT_PEM` | PEM certificate-chain value | Unset | REST TLS certificate chain supplied directly. Do not mix with file paths. |
| `CASSIE_REST_TLS_KEY_PEM` | PEM private-key value | Unset | REST TLS private key supplied directly. Do not mix with file paths. |
| `CASSIE_REST_TLS_ACM_CERT_ARN` | ACM certificate ARN | Unset | Exports a REST identity using the task's AWS credentials. Do not mix with file or PEM values. |
| `CASSIE_REST_TLS_REFRESH_INTERVAL_MS` | Positive integer milliseconds | `30000` | Background interval for file and ACM refreshes. Full handshakes can detect file changes earlier. |
| `CASSIE_REST_EXTERNAL_HTTPS` | Boolean | `false` | Allows a private REST HTTP listener behind a trusted HTTPS edge. Enables HSTS and `Secure` login/logout cookies. Pgwire TLS policy remains in effect, and forwarding headers are not trusted. |
| `CASSIE_ALLOW_INSECURE_NON_LOOPBACK_LISTEN` | Boolean | `false` | Allows a plaintext non-loopback listener only for a trusted private hop behind a TLS terminator. |
| `CASSIE_ADMIN_UI_DIR` | Directory path | `./ui/dist` | Directory containing the built Admin UI assets. |

### TLS identity sources and rotation

For a TLS-enabled listener, configure one complete pair of file paths or PEM
values, or one ACM certificate ARN. Mixed sources, partial pairs and unusable
identities fail startup.
Cassie checks certificate syntax throughout the chain and checks the leaf
certificate against its private key.

File identities are read at startup and at the listener's refresh interval,
including while idle. Full TLS handshakes also check the files' metadata and can
load a detected replacement before the next interval. The periodic read covers
changes that preserve file metadata. Certificate and key paths must resolve
to regular files. A failed read or validation logs a warning
and keeps the last valid certificate and expiry until a later refresh succeeds.
Established sessions continue using the TLS connection they already negotiated.

The PEM-value source uses the values loaded into the running process at
startup. Handshake checks reuse those values. To serve a different PEM-value
identity, start Cassie with the replacement values.

The ACM source exports the certificate at startup and refreshes it on the
listener's configured interval, including while idle. Cassie uses the ARN's
region and the application's AWS credentials. A failed export or validation
leaves the existing identity active and retries after the interval. See the
[AWS ACM certificate source guide](tls-acm-source.md).

Pgwire and REST log the active leaf certificate's UTC expiry (`expires_at`)
with the `protocol` field at listener startup and whenever a different
certificate chain becomes active. Each TLS listener checks the active expiry at
startup, on replacement, and once a minute while serving, even with no
connections. It warns when the certificate has at most 30 days left and when it
has expired. A rejected refresh leaves the previous certificate and expiry
active. The minute check only observes expiry. File and ACM interval refreshes
run in listener-owned background tasks.

Listener values must be literal socket addresses such as `127.0.0.1:5432`,
`0.0.0.0:8080`, or `[::1]:5432`. Hostnames are not supported, and malformed
listener values fail startup configuration preflight even when insecure
non-loopback listeners are explicitly allowed.

Non-loopback listeners fail closed unless their transport is protected by
Cassie TLS or `CASSIE_ALLOW_INSECURE_NON_LOOPBACK_LISTEN=true` explicitly
declares a trusted private hop. The Cassie server binary also requires an
explicit `CASSIE_ROOT_PASSWORD`; it has no built-in root password. Embedded
callers may construct a configuration without network authentication, but
network listeners reject an empty root password before accepting connections.

## Bootstrap Identity and Authentication Limits

| Variable | Allowed value | Default | Purpose |
| --- | --- | --- | --- |
| Root login username | `root` | `root` | Fixed administrative identity; it is not configurable. |
| `CASSIE_DEFAULT_DATABASE` | Non-empty database name | `postgres` | Database selected during bootstrap and by default connections. |
| `CASSIE_ROOT_PASSWORD` | Non-empty secret | Required by the server | Password accepted only for the fixed `root` administrative identity. The server binary fails startup when the variable is missing or empty. |
| `CASSIE_AUTH_USER_ATTEMPTS_PER_MINUTE` | Integer, minimum `1` | `10` | Process-local login token-bucket capacity per normalized user. |
| `CASSIE_AUTH_IP_ATTEMPTS_PER_MINUTE` | Integer, minimum `1` | `60` | Process-local login token-bucket capacity per peer IP. |
| `CASSIE_AUTH_RATE_LIMIT_MAX_ENTRIES` | Integer, minimum `1` | `4096` | Maximum tracked user/IP rate-limit entries before bounded overflow buckets are used. |

## OpenTelemetry traces

See [OpenTelemetry collection](local-diagnostics-contract.md#opentelemetry-collection)
for Collector and transport setup.

| Variable | Allowed value | Default | Purpose |
| --- | --- | --- | --- |
| `OTEL_ENABLED` | `true` or `false` | `false` | Enables OTLP gRPC trace and runtime metric export in the Cassie server binary. |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | HTTP(S) gRPC origin | `http://localhost:4317` | Shared Collector address. |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | HTTP(S) gRPC origin | Unset | Trace-specific Collector address. |
| `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` | HTTP(S) gRPC origin | Unset | Metrics-specific Collector address. |
| `CASSIE_OTEL_SAMPLE_RATIO` | Number from 0 through 1 | `1` | Fraction sampled of server traces that have no parent. A caller's sampling decision wins. |
| `CASSIE_OTEL_SLOW_STATEMENT_MS` | Positive integer milliseconds | Unset | Observe slow pgwire Simple Query statements and extended Execute. |
| `CASSIE_OTEL_STORAGE_SPANS` | `true` or `false` | `true` | Exports the storage engine's spans. |
| `OTEL_RESOURCE_ATTRIBUTES` | `key=value` pairs separated by commas | Unset | Sets `service.version`, `service.instance.id` and `deployment.environment.name`. Other keys are ignored. |
| `OTEL_EXPORTER_OTLP_HEADERS` | OTLP metadata header settings | Unset | Shared gRPC export headers. Supply credentials from deployment secrets. |
| `OTEL_EXPORTER_OTLP_TRACES_HEADERS` | OTLP metadata header settings | Unset | Trace-specific gRPC export headers. |
| `OTEL_EXPORTER_OTLP_METRICS_HEADERS` | OTLP metadata header settings | Unset | Metrics-specific gRPC export headers. |

The build reads `CASSIE_BUILD_REVISION`, a Dockerfile build argument, and appends
it to `service.version`. It has no effect at run time.

## UI sign-in with OpenID Connect

Set the six required `CASSIE_OIDC_*` settings together to enable browser sign-in.
Serve the UI and its REST endpoints on the same HTTPS origin. For a trusted
TLS-terminating edge, set `CASSIE_REST_EXTERNAL_HTTPS=true`. See the
[Auth0 setup walkthrough](oidc-ui-authentication.md#first-use-with-auth0).

| Variable | Allowed value | Default | Purpose |
| --- | --- | --- | --- |
| `CASSIE_OIDC_ISSUER` | HTTPS issuer URL | Unset | Exact issuer identifier in the provider's discovery document and tokens, including any trailing slash. |
| `CASSIE_OIDC_CLIENT_ID` | Non-empty string | Unset | Confidential web application client ID. |
| `CASSIE_OIDC_CLIENT_SECRET` | Non-empty secret | Unset | Client secret used by the server in the code exchange. |
| `CASSIE_OIDC_API_AUDIENCE` | Non-empty audience identifier | Unset | API audience of the access token carrying database grants. |
| `CASSIE_OIDC_REDIRECT_URI` | HTTPS callback URL | Unset | Exact public Cassie origin and path `/api/v1/auth/oidc/callback`, registered with the provider. |
| `CASSIE_OIDC_ROLE` | Existing non-admin Cassie role | Unset | Local role for schema and table grants. |
| `CASSIE_OIDC_PERMISSIONS_CLAIM` | JWT claim name | `permissions` | Access-token claim containing a JSON string array with grants such as `db:analytics` and `db:*`. |
| `CASSIE_OIDC_AUDIENCE_PARAMETER` | `audience`, `resource`, or `none` | `audience` | Selects the provider parameter for requesting the API's access token. Use `resource` for RFC 8707 or `none` if the provider selects the API through its own configuration. Cassie always verifies the configured API audience in the token. |
| `CASSIE_OIDC_CLIENT_AUTH_METHOD` | `client_secret_post` or `client_secret_basic` | Provider discovery | Overrides client authentication at the token endpoint. Cassie prefers advertised `client_secret_post` and falls back to advertised `client_secret_basic`. An override must match the provider's metadata and application registration. |
| `CASSIE_OIDC_SCOPES` | Space-separated OAuth scope tokens | Unset | Additional scopes to request along with `openid`. Up to 1,024 input bytes and 32 distinct extra scopes of at most 128 bytes each. Database grants come from the verified permissions claim. |

## Storage

Cassie and Fitz use the same storage-mode and provider vocabulary. Provider
names belong in `CASSIE_STORAGE_PROVIDER`, never in `CASSIE_STORAGE_MODE`.

| Variable | Allowed value | Default | Purpose |
| --- | --- | --- | --- |
| `CASSIE_STORAGE_MODE` | `memory`, `local`, or `cloud` | `local` | Selects ephemeral memory, persistent local disk, or cloud-backed storage. |
| `CASSIE_STORAGE_PATH` | Directory path | `./.cassie` | Persistent data directory when `CASSIE_STORAGE_MODE=local`. |
| `CASSIE_STORAGE_MEMORY_BUDGET_BYTES` | Positive integer bytes | Unset | Optional native Midge runtime memory budget. Cloud storage uses it only when the WAL recovery setting is supplied. |
| `CASSIE_STORAGE_CLOUD_WAL_RECOVERY_MEMORY_BUDGET_BYTES` | Positive integer bytes | Unset | Separate Midge startup WAL recovery allowance for cloud storage. Setting it opts cloud storage into independent startup and runtime limits. |
| `CASSIE_STORAGE_MEMTABLE_SIZE_BYTES` | Positive integer bytes | Unset | Optional native Midge memtable size for memory or local storage. Midge validates it against its memory pools. |
| `CASSIE_STORAGE_PROVIDER` | Provider identifier listed below | Unset | Required when `CASSIE_STORAGE_MODE=cloud`. |
| `CASSIE_STORAGE_CLOUD_DURABILITY` | `background` | `background` | Cloud writes acknowledge after an fsync of the local cache and upload asynchronously. Losing the cache before the upload can lose them. `strict` is rejected; Cassie does not offer synchronous cloud acknowledgment. Used only when `CASSIE_STORAGE_MODE=cloud`. |
| `CASSIE_STORAGE_PREFIX` | Object-key prefix | Empty | Optional namespace prefix for cloud objects. |
| `CASSIE_STORAGE_CACHE_PATH` | Directory path | `./.cassie-cloud-cache` | Local cache for cloud-backed storage. |
| `CASSIE_STORAGE_WRITER_GENERATION` | Positive unsigned integer | Unset | Enables Midge's generation-ordered writer handoff for shared local or cloud storage. Supply a strictly higher generation for every replacement, including rollback to an older Cassie image; Cassie never generates a process-local value. |
| `CASSIE_STORAGE_WRITER_DRAIN_GRACE_MS` | Unsigned integer milliseconds | 250 ms (Midge default) | Optional Midge transaction-drain grace. Valid only when `CASSIE_STORAGE_WRITER_GENERATION` is set. Unset preserves Midge's default. |
| `CASSIE_STORAGE_BUCKET` | Bucket name | Unset | Required by bucket-shaped providers unless an emulator default applies. |
| `CASSIE_STORAGE_CONTAINER` | Container name | Unset | Required by Azure Blob unless an emulator default applies. |
| `CASSIE_STORAGE_ENDPOINT` | URL | Unset | Custom or emulator provider endpoint. |
| `CASSIE_STORAGE_REGION` | Region name | Unset | Provider region. AWS also accepts `AWS_REGION` or `AWS_DEFAULT_REGION`. |
| `CASSIE_STORAGE_NAMESPACE` | Namespace name | Unset | Required by `oci-s3`. |
| `CASSIE_STORAGE_FORCE_PATH_STYLE` | Boolean | Provider-specific | Controls path-style addressing for S3-compatible providers. Defaults to `true` for `s3-compatible` and `false` for `oci-s3`. |

Writer handoff is disabled unless `CASSIE_STORAGE_WRITER_GENERATION` is set.
Empty, malformed, zero, overflowed, or partial settings fail startup. Handoff
is not supported for memory storage, including explicit in-memory constructors.
For the first migration from a legacy Midge writer, stop the old writer cleanly
before starting Cassie with a generation. Later replacements use Midge's
prepare/promote flow against the same shared local or cloud storage. Always
increase the generation for a rollback as well as a forward deployment.

When ordinary local or cloud storage fails to open because Midge reports an
existing writer lease, the server retries once per second for up to 60 seconds
before returning the last open error. A server that shuts down releases its
lease, but one that was killed leaves it to expire, so the next start waits
about 45 seconds. The listeners start after Midge grants the
lease and startup hydration succeeds. Midge remains responsible for lease
expiry and fencing. Explicit writer-generation handoff, embedded storage
construction, and other startup errors retain their existing behavior.

A shutdown request cancels queued open attempts. A native open already in
progress retains ownership until it returns, and the server closes any engine
that opened during shutdown before exiting. The retry window limits when
another attempt may be scheduled.

The runtime budget and memtable settings apply to memory and local storage,
including explicit local and in-memory constructors supplied with runtime
configuration. Midge validates that the budget has room for two memtable
generations and the transaction and compaction pools. Persistent modes also
need SST read capacity. Cassie query and connection limits apply separately.

Memory storage never flushes, so its memtables hold all of its data: twice the
memtable size for all families together. The automatic size is a third of the
native budget, so memory storage can fill two thirds of it. Raise
`CASSIE_STORAGE_MEMORY_BUDGET_BYTES` to hold more; a larger
`CASSIE_STORAGE_MEMTABLE_SIZE_BYTES` alone does not fit the budget and stops the
server from starting. A write that finds no room fails with `54000` and
`memory storage is full` after a few seconds, in which readers may let go of
superseded rows; reads continue.
Midge frees superseded versions there only once writes reach that limit, and it keeps one
entry for every distinct key a family has held until the family is dropped.
`DROP DATABASE` drops the database's family, so its tables, rows and catalog
go with it. Memory storage writes no lifecycle journal for creating or dropping
a database and no plan or full-text statistics entries to its Temp family. What
remains in the shared families is the database's name, about 200 bytes per
distinct name ever dropped, plus a similar entry for each role grant on its
objects. Reusing database names keeps a long-lived server at a steady level.
Each REST password login likewise leaves a similar entry for its session
token after the session expires or is revoked.

Cloud storage uses automatic runtime sizing unless you set both
`CASSIE_STORAGE_MEMORY_BUDGET_BYTES` and
`CASSIE_STORAGE_CLOUD_WAL_RECOVERY_MEMORY_BUDGET_BYTES`. A runtime value on
its own is ignored. The memtable override applies to memory and local
storage, which reject an explicit cloud replay allowance.

When the server detects a finite Linux cgroup v2 limit, it caps automatic cloud
runtime at three times one eighth of that limit. When the cap lowers the
runtime budget, Cassie preserves Midge's original automatic budget for startup
replay unless you set a separate recovery allowance. With a 512 MiB cgroup and
a native automatic budget of 256 MiB, this yields 192 MiB for runtime and
256 MiB for replay. With no finite cgroup, Midge sizes the automatic runtime
and default replay budgets.

Midge validates the replay allowance and requires at least 4 MiB. The exact
size needed to reopen depends on the acknowledged WAL. When Cassie supplies a
separate allowance, Midge checkpoints replayed data before admitting runtime work.
Cassie waits for Midge to grant writer authority before serving requests.
Startup logging and embedded native memory diagnostics expose the effective
replay allowance and last startup memory observation separately from the
native runtime counters. These observations measure Midge's accounted
reservations, while process and cgroup memory require separate measurement.

When the cloud server detects a finite cgroup memory limit, it caps Midge's
runtime flush threshold at one sixteenth of that limit, bounded by Midge's
ordinary threshold. A 512 MiB container therefore uses at most a 32 MiB flush
threshold. Startup logs report the effective threshold. This cap does not
change the WAL replay allowance.

On Linux with GNU libc, a cloud server with a detected CPU count of one and a
known cgroup memory limit of 512 MiB or less defaults to at most two glibc
allocation arenas. It applies this limit before creating runtime threads to
reduce process memory pressure. Startup logs report whether GNU libc accepted
the default. `MALLOC_ARENA_MAX` and `MALLOC_ARENA_TEST` take precedence whenever
set. Assignments to `glibc.malloc.arena_max` or `glibc.malloc.arena_test` in
`GLIBC_TUNABLES` also take precedence, including empty or malformed values.
Other glibc tunables on their own leave the default in effect.

On Linux with a cgroup memory limit of 1 GiB or less, the server disables transparent
huge pages for its process at startup. If `MIMALLOC_ALLOW_THP` is set, the server leaves
the choice to the allocator: `1` keeps huge pages and `0` disables them, at any limit.

Midge's automatic native memory budget uses roughly half of the effective
system memory limit, accounting for cgroups where available. It uses 512 MiB
when it cannot determine that limit.

Cassie uses Midge's automatic flush and compaction worker sizing. On
Linux, Midge resolves CPU affinity and cgroup quotas in millicores and
limits maintenance workers to its memory pools. A half-CPU allocation
uses one flush worker and one compaction worker. Storage startup logs
report the effective CPU budget and both worker counts. Compare those
settings with native reservations, retired memtable bytes, and cgroup
memory when qualifying a deployment profile.

During projector catch-up, writes across many tables can fill the aggregate
memtable allowance even when no individual table has reached its flush
threshold. Midge 0.6.2 initiates flushes under this aggregate pressure in
local and cloud storage. Memory storage must keep its data in RAM, so a
workload that exceeds its configured capacity may need a larger budget or
persistent storage. If a write receives SQLSTATE `57P03` from native write
admission, roll back and retry the transaction with backoff.
If new writes continue to fail after the load stops, capture the exact Cassie
build, storage mode, write-stall logs, and whether a read transaction is
still open. Preserve the data directory or cloud WAL for investigation if
reopening fails.

### Valid Storage Providers

These are the only valid values for both `CASSIE_STORAGE_PROVIDER` and
`FITZ_STORAGE_PROVIDER`.

| Provider | Required Cassie settings | Credential source and notes |
| --- | --- | --- |
| `aws-s3` | `CASSIE_STORAGE_BUCKET`; `CASSIE_STORAGE_REGION`, `AWS_REGION`, or `AWS_DEFAULT_REGION` | AWS SDK credential chain. |
| `s3-compatible` | `CASSIE_STORAGE_BUCKET`, `CASSIE_STORAGE_ENDPOINT` | Region defaults to `us-east-1`; path style defaults to true; S3 environment credentials. |
| `minio` | `CASSIE_STORAGE_BUCKET`, `CASSIE_STORAGE_ENDPOINT` | S3-compatible environment credentials. |
| `wasabi` | `CASSIE_STORAGE_BUCKET`, `CASSIE_STORAGE_REGION` | Endpoint defaults to `https://s3.<region>.wasabisys.com`; environment credentials. |
| `oci-s3` | `CASSIE_STORAGE_BUCKET`, `CASSIE_STORAGE_NAMESPACE`, `CASSIE_STORAGE_REGION` | OCI endpoint is derived unless overridden; environment credentials. |
| `azure-blob` | `CASSIE_STORAGE_CONTAINER` | Uses `AZURE_STORAGE_CONNECTION_STRING`, or `AZURE_STORAGE_ACCOUNT_NAME` with account key, SAS token, or default credentials. |
| `gcs` | `CASSIE_STORAGE_BUCKET` | Uses GCS HMAC variables, `GOOGLE_APPLICATION_CREDENTIALS`, or default credentials. |
| `sqrzl-s3` | None | Local emulator S3 front door; bucket defaults to `cassie`, endpoint to `http://127.0.0.1:9000`. |
| `sqrzl-azure` | None | Local emulator Azure front door with the same emulator defaults. |
| `sqrzl-gcs` | None | Local emulator GCS front door with the same emulator defaults. |

Every provider needs object versioning enabled on the bucket or container. Startup
of a new database fails without it.

Any other provider identifier fails startup. The `sqrzl-*` providers are
development emulators, not production provider choices: they always
authenticate with the compiled-in `admin`/`sqrzl-secret` credentials, and
startup fails if `CASSIE_STORAGE_ENDPOINT` is set to anything other than an
`http`/`https` URL whose host is exactly `localhost`, an address in
`127.0.0.0/8`, or `[::1]`. Endpoints with userinfo (`user@host`) or
percent-encoding in the authority are rejected, as are `localhost.`,
`0.0.0.0`, and IPv4-mapped IPv6 addresses.

All Cassie-owned bootstrap, schema, document, index, session, cache, recovery,
and maintenance commits use cloud-async durability. Local and memory writes use
WAL-backed buffered commits; cloud storage never receives Midge's local-only
`buffered` policy. None of these acknowledgments guarantees survival before a
later durability frontier.

### Cloud Credential Variables

| Variable | Used by | Purpose |
| --- | --- | --- |
| `AWS_REGION`, `AWS_DEFAULT_REGION` | `aws-s3` | Region fallback when `CASSIE_STORAGE_REGION` is unset. |
| Provider-native AWS/S3 credential variables | S3-family providers | Credential chain consumed by the storage provider. |
| `AZURE_STORAGE_CONNECTION_STRING` | `azure-blob` | Complete Azure connection configuration. |
| `AZURE_STORAGE_ACCOUNT_NAME` | `azure-blob` | Account name when no connection string is supplied. |
| `AZURE_STORAGE_ACCOUNT_KEY` | `azure-blob` | Shared-key credential. |
| `AZURE_STORAGE_SAS_TOKEN` | `azure-blob` | SAS credential alternative. |
| `GCS_HMAC_ACCESS_ID`, `GCS_HMAC_SECRET` | `gcs` | HMAC credential pair; both must be set together. |
| `GOOGLE_APPLICATION_CREDENTIALS` | `gcs` | Service-account file used when HMAC credentials are absent. |
| `GOOGLE_CLOUD_PROJECT` | `gcs` | Optional project identifier override. |

## Query and Resource Limits

| Variable | Allowed value | Default | Purpose |
| --- | --- | --- | --- |
| `CASSIE_QUERY_TIMEOUT_MS` | Unsigned milliseconds; `0` disables the deadline | `30000` | Per-query execution deadline. |
| `CASSIE_MAX_RESULT_ROWS` | Unsigned integer | Unset; no row limit | Maximum rows returned by a query. The query memory budget applies either way. |
| `CASSIE_CTE_RECURSION_DEPTH` | Unsigned integer | No limit | Most steps of a recursive query. Without it only the query timeout and the memory budget end a recursion that has no end. |
| `CASSIE_QUERY_MEMORY_BUDGET_BYTES` | Unsigned bytes | `268435456` (256 MiB) | Accounted memory budget for one query. A finite cgroup caps it at the shared query allowance. |
| `CASSIE_SHARED_QUERY_MEMORY_BUDGET_BYTES` | Positive bytes | A finite cgroup's query allowance, otherwise unset | Shared budget for accounted request and retained pgwire memory across one Cassie runtime. |
| `CASSIE_REPEATABLE_READ_HISTORY_MEMORY_BUDGET_BYTES` | Unsigned bytes | `10485760` | Accounted limit, per physical database family, for listing the rows that commits changed while a `REPEATABLE READ` transaction is open. It never refuses a write: a commit whose rows do not fit is remembered by its tables, and an older `REPEATABLE READ` transaction that writes such a table may then fail with `40001` although its own rows are unchanged. |
| `CASSIE_REPEATABLE_READ_HISTORY_AGGREGATE_MEMORY_BUDGET_BYTES` | Unsigned bytes | Effective per-family limit | Combined allowance for the same reservations across all database families. |
| `CASSIE_MAX_QUERY_WORKERS` | Integer, minimum `1` | `64` | Global concurrent query-worker budget. |
| `CASSIE_PARALLEL_SCAN_WORKERS` | Unsigned integer | `1` | Scan worker setting used by eligible plans. |
| `CASSIE_PARALLEL_SCORING_WORKERS` | Unsigned integer | `1` | Vector/full-text scoring worker setting used by eligible plans. |
| `CASSIE_PARALLEL_AGGREGATION_WORKERS` | Unsigned integer | `1` | Aggregation worker setting used by eligible plans. Results match single-worker aggregation exactly: integer SUM overflow is detected at the row-order running total, and groups whose SUM/AVG folded a float (or an integer AVG beyond exact `f64` range) are re-aggregated serially (fallback reason `float-sum-requires-row-order`). |
| `CASSIE_PGWIRE_MAX_CONNECTIONS` | Admission limit | `256` | Pgwire connection limit. |
| `CASSIE_REST_MAX_CONNECTIONS` | Admission limit | `512` | REST connection limit. |
| `CASSIE_PGWIRE_MAX_PENDING_HANDSHAKES` | Admission limit | `32` | Concurrent pgwire handshakes per listener. |
| `CASSIE_REST_MAX_PENDING_TLS_HANDSHAKES` | Admission limit | `32` | Concurrent REST TLS handshakes per listener. |
| `CASSIE_PGWIRE_MAX_OVERFLOW_CONNECTIONS` | Admission limit | `16` | Pgwire overflow connections per listener. |
| `CASSIE_REST_MAX_OVERFLOW_CONNECTIONS` | Admission limit | `16` | REST overflow connections per listener. |
| `CASSIE_MAX_PASSWORD_AUTH_WORKERS` | Admission limit | `8` | Concurrent password-authentication workers shared by a Cassie runtime. |
| `CASSIE_REST_MAX_BLOCKING_WORKERS` | Admission limit | `64` | Concurrent REST blocking workers shared by a Cassie runtime. |
| `CASSIE_REST_MAX_SESSIONS_PER_USER` | Integer, minimum `1` | `16` | Active REST sessions allowed per normalized user. |
| `CASSIE_REST_WRITE_TIMEOUT_MS` | Milliseconds, minimum `1` | `10000` | REST response-write idle timeout. |
| `CASSIE_PGWIRE_WRITE_TIMEOUT_MS` | Milliseconds, minimum `1` | `10000` | Pgwire response-write idle timeout. |
| `CASSIE_PGWIRE_LOG_STATEMENT_FAILURES` | Boolean | `false` | Emit rate-limited, redacted pgwire statement failure events. |
| `CASSIE_PGWIRE_SORT_SPILL_MEMORY_BYTES` | Positive bytes | Unset | Memory allowance for each native ordered scratch owner. |
| `CASSIE_PGWIRE_SORT_SPILL_DISK_BYTES` | Positive bytes | Unset | Private local disk allowance for each owner, including overlapping run merges. |
| `CASSIE_PGWIRE_SORT_SPILL_MAX_OWNERS` | Positive owner count | Unset | Concurrent native ordered scratch owners per Cassie runtime. |

Numeric and Boolean settings fall back to the documented defaults when their
syntax is invalid. Minimum-bounded settings clamp smaller values to their
minimum. The eight admission limits use the effective range `1` through
Tokio's `Semaphore::MAX_PERMITS` (`usize::MAX >> 3` on the target). Zero becomes
one. A value above the maximum reports a configuration error that names the
setting. Programmatic configurations use the same range.

Supply all three sort spill settings to enable the local pgwire path. Cassie
rejects partial, zero, malformed, and overflowing values. The owner count must
fit Tokio's admission range, and the disk allowance multiplied by the owner
count must fit an unsigned 64-bit byte count. The setting requires persisted
local storage. Midge also enforces its engine-wide memory and disk allowances.
The [pgwire transaction contract](pgwire-transaction-contract.md#local-paged-order-by-spill)
defines when a query can use the configured capacity.

Runtime metrics expose `pgwire.admission_events_total` and
`rest.admission_events_total`, including saturation, overflow, timeout, and
worker admission counters. `pgwire.active_overflow_connections`,
`rest.active_overflow_connections`, `pgwire.active_password_auth_workers`, and
`rest.active_blocking_workers` report current usage across the shared runtime.
The password-worker gauge includes REST and pgwire password authentication.

Bursts queue instead of failing. Only the pgwire connection limit refuses a
client: once it is reached, a new connection receives `too many connections`.
Every admitted connection waits for the capacity it needs next, and the
connection limit bounds how many clients can wait.

A connection admitted while every pending-handshake slot is busy waits for a
slot. The 10-second handshake timeout or server shutdown ends the wait and
closes the connection.

An admitted pgwire password handshake waits for a shared password worker for
up to 9 seconds, one second short of the handshake timeout. Server shutdown or
the client closing the connection ends the wait sooner. If a worker is still
unavailable, Cassie returns SQLSTATE `53300` with `password authentication
capacity exhausted`. Waiting and capacity rejections do not use
authentication rate-limit credit.

An accepted Simple Query or extended Execute of any statement, including DDL
and session commands, waits for SQL worker capacity before Cassie starts
blocking execution. The wait counts toward the statement's own deadline: the
session `statement_timeout`, or the configured query timeout. A statement
whose deadline passes while it waits fails with the statement timeout,
SQLSTATE `57014`. With neither timeout set, the statement waits until a worker
frees. Cancellation and listener shutdown end a pending wait. This includes
each Execute that reads a further page of a table through a row-limited portal,
which also starts its own statement timeout. `COPY ... TO STDOUT` waits the
same way, as does `COPY ... FROM STDIN ... WHERE`, which holds one worker while
it filters and stores the uploaded rows. A pgwire
connection with an open transaction can complete or roll back that
transaction when every SQL worker is busy. The admitted connection limit
bounds these transaction completions.

### Finite Linux container memory

When the server can resolve a finite cgroup v2 memory limit for its own
process, it uses the smallest finite limit of its visible cgroup ancestors.
Startup logs the effective storage and query budgets and admission counts.
The server uses these effective settings for storage, query execution, and
both listeners. Embedded constructors use the supplied runtime configuration
directly.

For local and memory storage, the ceiling is three times one eighth of the
detected limit, with the eighth rounded down to whole bytes. The server applies
the ceiling to the configured native budget or to Midge's automatic budget when
the setting is omitted. It uses the same ceiling for automatic cloud runtime
and honors an explicit cloud runtime budget when a recovery setting is supplied.
One eighth is the ceiling for the shared accounted query allowance. A smaller
explicit value sets the shared limit. One query may use up to its own budget or
the whole shared limit, whichever is smaller. The active worker count is the
shared limit divided by 10 MiB, or by the query budget when that is smaller, so
raising the query budget does not lower concurrency. Queries that together
exceed the shared limit fail with SQLSTATE `54000`. The result cache, lane cache,
per-family repeatable-read history limit, and aggregate history limit are each
capped at one thirty-second.
At 512 MiB and one effective CPU, the resulting maxima are 192 MiB for
local, in-memory, or automatically sized cloud native runtime, 64 MiB for all
active queries together with one worker, 16 MiB for the result cache, one password worker,
16 admitted pgwire connections, and 8 REST connections. A default query's
256 MiB budget becomes 64 MiB.

Runtime-issued requests and each pgwire portal owner keep their individual
budget and charge the same reservations to the shared budget. Suspended
portals, results, and response buffers that carry those reservations count until
their final owner releases them. The query metrics report the effective
`shared_memory_budget_bytes`, `shared_current_accounted_memory_bytes`, and
`shared_peak_accounted_memory_bytes` separately from the last query's budget
usage. Exhaustion returns SQLSTATE `54000`.

The per-family and aggregate repeatable-read history limits both apply to
family headers, staged row keys, active captures, and retained changes.
Exhaustion of either limit rejects the affected allocation before native
publication. An explicit aggregate value can be smaller or larger than the
family limit, subject to the container ceiling. Zero leaves no capacity for
history reservations. In `/metrics`, `storage.repeatable_read_history` reports
`per_family_limit_bytes`, `aggregate_limit_bytes`, `aggregate_current_bytes`,
and `aggregate_peak_bytes`. The last two fields measure Cassie's history ledger
separately from native Midge reservations and process memory.

The listener counts use a nominal 2 MiB per connection for sizing ordinary
session overhead. That overhead, unreserved wire bodies, allocator and
kernel memory, and native storage buffers have separate lifetimes or limits.
Measure cgroup memory for process-wide sizing.

Size the sum of physical connection pool maxima across all application
replicas within the effective pgwire connection count from the startup log.
Leave room for administrative sessions and deployment overlap. For example,
five replicas with a total of 15 pooled connections leave one slot on the
16-connection profile above. Limit concurrent startup and use jittered
backoff for retryable work or connections. A burst within the connection
limit queues: statements wait for SQL workers, and connections wait for
handshake slots and password workers, so a larger burst takes longer rather
than failing. `too many connections` means the listener could not admit
another connection. When the overflow path is full, the client may see a
connection loss. SQLSTATE `57014` after a long wait means the statement's own
timeout passed while it queued for a worker.

## Caches, Feedback, and Adaptive Execution

| Variable | Allowed value | Default | Purpose |
| --- | --- | --- | --- |
| `CASSIE_EXECUTION_RESULT_CACHE_ENABLED` | Boolean | `true` | Enables the execution-result cache. |
| `CASSIE_EXECUTION_RESULT_CACHE_MAX_ENTRIES` | Unsigned integer | `64` | Maximum result-cache entries. |
| `CASSIE_EXECUTION_RESULT_CACHE_MAX_BYTES` | Unsigned bytes | `67108864` | Maximum serialized SQL result-cache payload bytes; retained capacity is reported separately. |
| `CASSIE_LANE_CACHE_MAX_BYTES` | Unsigned bytes | `67108864` | Maximum bytes of decoded typed column lanes kept for repeated full scans of unchanged heap tables; `0` disables the cache. A cached table is served only to snapshots that see exactly the rows it was read from, and any committed change to the table retires its entry. Disabled for shared-storage writer handoff (`CASSIE_STORAGE_WRITER_GENERATION`) and cloud storage. Activity is reported under `storage.lane_cache` in `/metrics`. |
| `CASSIE_ROW_CACHE_MAX_BYTES` | Unsigned bytes | `33554432` | Maximum bytes of raw heap rows kept for repeated point reads (primary-key and index lookups) of unchanged heap tables; `0` disables the cache. A cached row is served only to snapshots that see exactly the row it was read from, and any committed change to its table retires the entry. Capped at 1/32 of the container memory limit. Disabled for shared-storage writer handoff (`CASSIE_STORAGE_WRITER_GENERATION`) and cloud storage. A quarter of the same budget holds the results of repeated scalar index probes under the same rule. Activity is reported under `storage.row_cache` and `storage.index_probe_cache` in `/metrics`. |
| `CASSIE_PLAN_CACHE_ENTRIES` | Unsigned integer | `128` | Maximum cached plans. |
| `CASSIE_CF2_PLAN_TTL_SECONDS` | Unsigned seconds | `900` | Stable CF2 plan-cache lifetime. Memory storage keeps no CF2 plan cache: it would only duplicate the in-process cache. |
| `CASSIE_CF2_PLAN_CANDIDATE_TTL_SECONDS` | Unsigned seconds | `300` | Candidate CF2 plan-cache lifetime. |
| `CASSIE_CF2_FULLTEXT_STATS_TTL_SECONDS` | Unsigned seconds | `300` | Cached full-text statistics lifetime. Memory storage does not cache them in CF2. |
| `CASSIE_FEEDBACK_ENTRIES` | Unsigned integer | `128` | Maximum retained operator-feedback entries. |
| `CASSIE_FEEDBACK_TTL_SECONDS` | Unsigned seconds | `900` | Operator-feedback entry lifetime. |
| `CASSIE_OPERATOR_FEEDBACK_ENABLED` | Boolean | `false` | Enables feedback-informed planning. |
| `CASSIE_VECTORIZED_JOINS_ENABLED` | Boolean | `false` | Enables eligible vectorized join execution. |
| `CASSIE_VECTORIZED_JOIN_BATCH_SIZE` | Unsigned integer | `1024` | Vectorized join batch size. |
| `CASSIE_ADAPTIVE_EXECUTION_ENABLED` | Boolean | `false` | Enables adaptive execution decisions. |
| `CASSIE_ADAPTIVE_MIN_COST_SAVINGS_BPS` | Unsigned basis points | `500` | Minimum estimated savings required for an adaptive candidate. |
| `CASSIE_ADAPTIVE_MIN_CONFIDENCE_BPS` | Unsigned `u16` basis points | `0` | Minimum confidence required for an adaptive candidate. |
| `CASSIE_OPERATOR_SWITCHING_ENABLED` | Boolean | `false` | Enables runtime operator switching. |
| `CASSIE_OPERATOR_SWITCH_JOIN_ROW_THRESHOLD` | Unsigned rows | `4096` | Join-row threshold considered by operator switching. |
| `CASSIE_ADAPTIVE_CANDIDATE_MIN` | Unsigned integer | `16` | Minimum adaptive candidate count. |
| `CASSIE_ADAPTIVE_CANDIDATE_MAX` | Unsigned integer | `100000` | Maximum adaptive candidate count. |

## Embedding Provider Selection

| Variable | Allowed value | Default | Purpose |
| --- | --- | --- | --- |
| `CASSIE_EMBEDDINGS_PROVIDER` | `disabled`, `fallback`, `openai`, `openai_compatible`, `tei`, `ollama`, `voyage`, `cohere`, or `local` | `disabled` | Selects the embedding provider. `fallback` is accepted as a disabled-provider compatibility value. |
| `CASSIE_EMBEDDINGS_MAX_RESPONSE_BYTES` | Integer bytes, minimum `1` | `8388608` | Maximum success or error response body accepted from a remote embedding provider. |

An unknown provider fails startup. Settings for providers other than the
selected provider have no effect.

Remote providers retry transient connection failures and HTTP 429 or 5xx responses up to the
selected provider's `*_MAX_RETRIES` value **after** the initial request. Zero disables retries.
Retry waits are bounded by the request timeout and the active query deadline. Cancellation
interrupts an active request. A controlled empty document batch still observes cancellation and
deadlines, and an active empty batch skips the remote request.

Cassie uses the provider's document operation when deriving a vector from a stored row,
including SQL writes and index backfill. Vector search uses the query operation. Remote
responses must have finite coordinates after conversion to `f32`. Cassie also checks dimensions
and finiteness before publishing a query embedding from any provider into its cache. A rejected
response leaves the query eligible to fetch a replacement.

Cassie does not infer a hosted service's quota or override `Retry-After`, so operators should
choose retry counts and query deadlines from that service's current rate-limit policy and
monitor rejected requests. Authentication
and rate-limit behavior is verified with deterministic mock providers; this is protocol evidence,
not a hosted-availability or account-authorization guarantee.

### OpenAI

| Variable | Allowed value | Default | Purpose |
| --- | --- | --- | --- |
| `CASSIE_OPENAI_API_KEY` | Secret string | Empty | OpenAI API key. Required for successful remote requests. |
| `CASSIE_OPENAI_MODEL` | Model name | `text-embedding-3-small` | Embedding model. |
| `CASSIE_OPENAI_BASE_URL` | URL | Provider default | Optional endpoint override. |
| `CASSIE_OPENAI_TIMEOUT_SECONDS` | Unsigned seconds | `30` | Request timeout. |
| `CASSIE_OPENAI_MAX_BATCH_SIZE` | Unsigned integer | `16` | Maximum documents per request batch. |
| `CASSIE_OPENAI_MAX_RETRIES` | Unsigned integer | `3` | Maximum retry count. |

### OpenAI-Compatible

| Variable | Allowed value | Default | Purpose |
| --- | --- | --- | --- |
| `CASSIE_EMBEDDINGS_BASE_URL` | URL | Empty | OpenAI-compatible endpoint; must be configured for successful requests. |
| `CASSIE_EMBEDDINGS_API_KEY` | Optional secret string | Unset | Bearer credential for the compatible endpoint. |
| `CASSIE_EMBEDDINGS_MODEL` | Model name | `BAAI/bge-small-en-v1.5` | Embedding model. |
| `CASSIE_EMBEDDINGS_DIMENSIONS` | Unsigned integer | `384` | Output vector dimensions. |
| `CASSIE_EMBEDDINGS_TIMEOUT_SECONDS` | Unsigned seconds | `30` | Request timeout. |
| `CASSIE_EMBEDDINGS_MAX_BATCH_SIZE` | Unsigned integer | `16` | Maximum documents per request batch. |
| `CASSIE_EMBEDDINGS_MAX_RETRIES` | Unsigned integer | `3` | Maximum retry count. |

### TEI

| Variable | Allowed value | Default | Purpose |
| --- | --- | --- | --- |
| `CASSIE_TEI_BASE_URL` | URL | `http://127.0.0.1:8080` | Provider endpoint. |
| `CASSIE_TEI_MODEL` | Model name | `BAAI/bge-small-en-v1.5` | Embedding model. |
| `CASSIE_TEI_DIMENSIONS` | Unsigned integer | `384` | Output vector dimensions. |
| `CASSIE_TEI_TIMEOUT_SECONDS` | Unsigned seconds | `30` | Request timeout. |
| `CASSIE_TEI_MAX_BATCH_SIZE` | Unsigned integer | `32` | Maximum documents per request batch. |
| `CASSIE_TEI_MAX_RETRIES` | Unsigned integer | `3` | Maximum retry count. |

### Ollama

| Variable | Allowed value | Default | Purpose |
| --- | --- | --- | --- |
| `CASSIE_OLLAMA_BASE_URL` | URL | `http://127.0.0.1:11434` | Provider endpoint. |
| `CASSIE_OLLAMA_MODEL` | Model name | `nomic-embed-text` | Embedding model. |
| `CASSIE_OLLAMA_DIMENSIONS` | Unsigned integer | `768` | Output vector dimensions. |
| `CASSIE_OLLAMA_TIMEOUT_SECONDS` | Unsigned seconds | `30` | Request timeout. |
| `CASSIE_OLLAMA_MAX_BATCH_SIZE` | Unsigned integer | `16` | Maximum documents per request batch. |
| `CASSIE_OLLAMA_MAX_RETRIES` | Unsigned integer | `3` | Maximum retry count. |

### Voyage

| Variable | Allowed value | Default | Purpose |
| --- | --- | --- | --- |
| `CASSIE_VOYAGE_API_KEY` | Secret string | Empty | Provider API key; required for successful remote requests. |
| `CASSIE_VOYAGE_BASE_URL` | URL | `https://api.voyageai.com` | Provider endpoint. |
| `CASSIE_VOYAGE_MODEL` | Model name | `voyage-3.5-lite` | Embedding model. |
| `CASSIE_VOYAGE_DIMENSIONS` | Unsigned integer | `1024` | Output vector dimensions. |
| `CASSIE_VOYAGE_TIMEOUT_SECONDS` | Unsigned seconds | `30` | Request timeout. |
| `CASSIE_VOYAGE_MAX_BATCH_SIZE` | Unsigned integer | `16` | Maximum documents per request batch. |
| `CASSIE_VOYAGE_MAX_RETRIES` | Unsigned integer | `3` | Maximum retry count. |

### Cohere

| Variable | Allowed value | Default | Purpose |
| --- | --- | --- | --- |
| `CASSIE_COHERE_API_KEY` | Secret string | Empty | Provider API key; required for successful remote requests. |
| `CASSIE_COHERE_BASE_URL` | URL | `https://api.cohere.com` | Provider endpoint. |
| `CASSIE_COHERE_MODEL` | Model name | `embed-v4.0` | Embedding model. |
| `CASSIE_COHERE_DIMENSIONS` | Unsigned integer | `1536` | Output vector dimensions. |
| `CASSIE_COHERE_TIMEOUT_SECONDS` | Unsigned seconds | `30` | Request timeout. |
| `CASSIE_COHERE_MAX_BATCH_SIZE` | Unsigned integer | `96` | Maximum documents per request batch. |
| `CASSIE_COHERE_MAX_RETRIES` | Unsigned integer | `3` | Maximum retry count. |

### Local

| Variable | Allowed value | Default | Purpose |
| --- | --- | --- | --- |
| `CASSIE_LOCAL_MODEL` | Model label | `cassie-local-hash-v1` | Local deterministic provider model label. |
| `CASSIE_LOCAL_DIMENSIONS` | Unsigned integer | `384` | Output vector dimensions. |

## Benchmark and Compatibility Harness Variables

These variables are read by repository benchmarks or optional compatibility
tests. The Cassie server runtime does not read them.

| Variable | Allowed value | Default | Consumer |
| --- | --- | --- | --- |
| `CASSIE_BENCH_SOAK_DURATION_SECONDS` | Positive seconds | `3600` | Tier 6 benchmark duration; the command-line option takes precedence. |
| `CASSIE_BENCH_DEPLOYMENT_PROFILE_ID` | Deployment-profile identifier | Unset | Benchmark evidence metadata. |
| `CASSIE_BENCH_RUN_ID` | Unique run identifier | Unset | Groups complete benchmark evidence. |
| `CASSIE_PSQL_BIN` | Executable path | Unset | Overrides the `psql` the compatibility test runs. Without it the test searches the PostgreSQL 18 install directories, then `PATH`, and fails if absent. |

## Removed or Unsupported Variables

| Variable | Status | Replacement |
| --- | --- | --- |
| `CASSIE_ADMIN_USER` | Removed; the root identity is fixed | Use username `root`. |
| `CASSIE_ADMIN_PASSWORD` | Removed | Use `CASSIE_ROOT_PASSWORD`. |
| `CASSIE_ADMIN_PASSWORD_FILE` | Removed | Inject `CASSIE_ROOT_PASSWORD` through the deployment secret mechanism. |
| `CASSIE_MIDGE_DATA_DIR` | Removed | Use `CASSIE_STORAGE_PATH`. |
| `CASSIE_MIDGE_ALLOW_FALLBACK` | Removed | Use `CASSIE_STORAGE_MODE=memory` explicitly. |
| `CASSIE_TEMP_SPILL_BUDGET_BYTES` | Ignored; not a runtime setting | Use `CASSIE_QUERY_MEMORY_BUDGET_BYTES`. |
