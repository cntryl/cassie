# Pgwire password login profile

[Issue #2072](https://github.com/cntryl/cassie/issues/2072) needs a measured
breakdown of repeated logins. Run the Tier 5 connection benchmark on an isolated
Unix host with one CPU and 2 GiB of memory. Record the source revision,
executable identity, host and resource limits. The benchmark reports the
visible cgroup settings when available. A different allocation is a local
diagnostic.

On GitHub Actions, manually run **Bench Endurance** with `profile=full`.
The connection-storm owner completes its ordinary benchmark, then profiles
the exact same benchmark executable in a private Linux ARM64 container. The
container gives the combined client and Cassie server process a one-CPU quota
and 2 GiB of memory. The fixture verifies the effective cgroup limits before
timing and connects only through loopback inside that container. Its
`password-login-2072` artifact includes the executable and runtime image
identities, quota, per-connection samples, worker counts and CPU attribution.
The standard build reports integer millisecond wall time from dispatch through
completion and exact start/completion counts. Feature builds also provide the
nanosecond worker phase counters below.

The standalone Unix profile remains available with the observation feature:

```sh
CASSIE_STORAGE_MODE=memory BENCH_PASSWORD_LOGIN_PROFILE=1 CARGO_PROFILE_BENCH_DEBUG=1 cargo bench --locked -p cassie-e2e --features replay-benchmark-observation --bench tier5_connection_storm
```

The profile owns a loopback listener and a fresh memory server per window. Its
generated password stays within the process. The server uses its default
authentication budgets and worker limits. Each client opens a new connection,
executes `SELECT 1` with the extended protocol, verifies the result and closes
the connection. One warmup establishes the lazy hashes and completes before
the measured work. One and four clients each run three two-second windows plus
a separate CPU sampling window. In-flight operations finish before the clock
stops. Every completed login must have a matching authentication worker and
query. No rejected login can count as a completed sample.

Retain the JSON lines. The unprofiled windows report completed connections per
second, each connection's time to readiness, query time and close time. The
worker counters cover dispatch, the whole authentication operation and cleanup.
These totals overlap the client's time to readiness and can overlap one another
when clients run concurrently. The process CPU clock includes the driver and
server threads. These are embedded measurements with real pgwire transport,
independent of Docker parity runs.

The additional window samples process CPU at 99 Hz. Each stack containing
Cassie's `verify_password` or the Argon2 implementation counts once. A stack
identified as password generation is excluded. This warmed, login-only fixture
does not create roles during sampling. Counts distinguish verification, other
work and unresolved stacks. The verification share uses all samples in the
denominator, including unresolved ones. Compare the sampled CPU estimate
against the actual process CPU clock to check coverage. Missing symbols and
incomplete stacks can reduce the observed share. A profile without positive
verification samples fails. Sampled shares cannot establish the elapsed time
of a particular login.

The security contract keeps full Argon2 verification on each admitted attempt.
Unknown users use the dummy hash. Successful logins refund their credits and
failed attempts retain the normal user and peer limits. There is no credential
cache or reusable proof of an earlier password check. Rotation, login
revocation and role replacement must affect the next connection. The
benchmark quantifies the cost of those protections. It establishes no speed
target or change to the login protocol.
