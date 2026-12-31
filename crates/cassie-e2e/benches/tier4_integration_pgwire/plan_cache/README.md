# Plan-cache read diagnostic

The sidecar belongs to the `tier4_integration_pgwire` benchmark. Its selector is
manual **Bench Integration** with `profile=full` on native Linux ARM64. The
existing benchmark artifact includes
`target/stress/tier4-integration-pgwire-plan-cache-1871.json` when the sidecar
completes.

The run uses fresh local Midge storage, disabled execution-result caching, and
two authenticated stock `tokio-postgres` loopback connections. It loads the
committed seed-42 RBAC fixture and checks every ordered result for the indexed
user lookup and the missing-membership query. For each query, 15 cycles rotate
idle, unrelated insert followed by commit, and unrelated insert followed by
rollback. Each arm warms the read three times, applies its writer action and
measures the next read separately from the following two. The receipt includes
raw wall times, p50/p95, cache snapshots before and after each read, writer time
and data epochs, and the ordered IDs verified in the unrelated table. The
writer action, cache snapshots, and result checks sit outside each timed read.

A separate untimed sequence checks the first compilation, second-read
promotion, and an L2 hit after explicitly clearing the in-memory plan cache.
The receipt reports actual resident L1 entry counts and visible serialized L2
key/value bytes in Midge's Temp family. Deep retained L1 bytes, Midge file
allocation, obsolete versions, and WAL bytes are outside those measures. Clean
restart and the broader invalidation matrix have separate witnesses under
[#1871](https://github.com/cntryl/cassie/issues/1871).
