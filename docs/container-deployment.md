# Container deployment

Use two network paths. An HTTPS edge serves the Admin UI and REST API and
forwards HTTP to Cassie. Application clients reach pgwire on a separate private
port with TLS terminating in Cassie. Restrict access to each target port to the
callers that need it.

## Cassie task settings

Use the following environment on the Cassie container. Provide
`CASSIE_ROOT_PASSWORD` through your secret store and configure persistent
storage separately. Keep the global plaintext override unset.

```dotenv
CASSIE_REST_LISTEN=0.0.0.0:8080
CASSIE_REST_EXTERNAL_HTTPS=true
CASSIE_PGWIRE_LISTEN=0.0.0.0:5432
CASSIE_PGWIRE_TLS_CERT_FILE=/run/cassie/tls/chain.pem
CASSIE_PGWIRE_TLS_KEY_FILE=/run/cassie/tls/key.pem
```

Allow only the HTTPS edge to reach the REST target. Use `/readyz` for its HTTP
readiness check. Allow only the database clients to reach pgwire. Issue the
server certificate for the private DNS name the clients use and give them the
CA's public root. For libpq set `sslmode=verify-full` and `sslrootcert` to
the CA path. Mount the server PEM files read-only. Replace the Cassie task or pod
to load renewed certificates. During CA rotation, roll out the new root to clients
before switching the server certificate.

The REST listener closes a kept-alive connection 10 seconds after its last
answer. An HTTP client or load balancer that reuses connections needs a shorter
idle timeout, or its next request can fail with a closed connection.

## Stopping the server

`SIGTERM` or `SIGINT` stops Cassie in order. Both listeners stop accepting
connections, and the server waits for the work it has admitted before it closes
storage and exits. A pgwire session ends like this:

- An idle session receives the `FATAL` error `57P01` (`terminating connection due
  to administrator command`) at once, and the connection closes. An open
  transaction is rolled back. A `COPY FROM STDIN` that still waits for data ends
  the same way and stores nothing.
- A running statement continues to its end or to its deadline
  (`CASSIE_QUERY_TIMEOUT_MS`, or the session's `statement_timeout`). The client
  receives the answer and then `57P01`.
- A statement that waits for a query worker is canceled with `57014`. This
  includes the later statements of a message with several.

Outside a transaction block, a write is confirmed when `ReadyForQuery` follows its
answer and no error came before it. Inside a block, nothing is confirmed before
the `ReadyForQuery` of its `COMMIT`. When the connection ends without
`ReadyForQuery`, the client cannot know the outcome and must check before it
repeats the write:

- A single `INSERT`, `UPDATE`, `DELETE` or `TRUNCATE` outside a block that uses the
  extended protocol, as most drivers do, commits at its `Sync` message. When the
  `Sync` arrived before the stop, the write is stored and the client receives
  `ReadyForQuery` before `57P01`. A later statement that was sent with it does not
  start. Without a `Sync` the write is rolled back, and the client can receive the
  command tag and then `57P01`. As a simple query it commits and is confirmed.
- A `COMMIT`, or a schema change outside a block, that runs at the stop
  takes effect, although the extended protocol then sends no `ReadyForQuery`.
- A simple query with several statements is rolled back when the stop cancels one
  of them, also for the statements that have already sent their command tag. Only
  what a `COMMIT` in the same message has already stored stays.

`57P01` tells a driver or connection pool that this was a planned stop and that it
can connect again.

A stop takes about as long as the longest running statement needs. These settings
and statements decide the longest time:

- `CASSIE_QUERY_TIMEOUT_MS`, 30 seconds by default. With `0` there is no limit.
- `CASSIE_PGWIRE_WRITE_TIMEOUT_MS` and `CASSIE_REST_WRITE_TIMEOUT_MS`, 10 seconds
  by default, for a client that stops reading its answer. The time starts again
  whenever the client reads something, so a client that reads a large answer
  slowly delays the stop until it has all of it.
- `BACKUP DATABASE` has no deadline, and `CREATE INDEX` can run past its deadline.
- Closing one connection takes at most one second, and all are closed at the same
  time. Closing storage comes last.

Give the container a longer grace period than that: `docker stop -t`, or
`terminationGracePeriodSeconds` in Kubernetes. The defaults of 10 seconds for
Docker and 30 seconds for Kubernetes are too short for the default deadline. When
the grace period ends first, the process is killed: clients lose their connection
without a message, and Cassie recovers the committed data at the next start.

## Cloud writer lease loss

In cloud mode without `CASSIE_STORAGE_WRITER_GENERATION`, Midge's terminal
lease-loss notification makes Cassie shut down and exit with status `75`.
After cloud lease loss or writer retirement, `/health` reports `ready: false`
and `/readyz`, `/healthz`, and `/startupz` return HTTP `503` while the
server can still answer probes. On a lease-loss shutdown, Cassie stops
admitting work, waits for admitted cleanup, and logs the lease loss before
exiting.

During startup, an operator stop can retire an in-flight storage open before
the server adopts the engine. Cassie waits for that open to finish cleanup
and uses the normal shutdown status. Once the server owns the opened engine,
a latched definitive loss takes precedence when it selects the shutdown reason.

Use a restart-on-failure policy for cloud-backed Cassie. A replacement opens
storage through ordinary startup and must obtain the writer lease before it
serves traffic. When `CASSIE_STORAGE_WRITER_GENERATION` is configured, manage
replacement with a strictly increasing generation. Native health also becomes
unavailable on directed retirement, so its boolean does not trigger an
automatic same-generation restart.

## Fargate and Azure Container Apps

- **ECS Fargate** uses an HTTPS ALB with HTTP IP targets on `8080`. Use a Cloud
  Map private DNS name for direct pgwire or an internal NLB with a TCP listener
  and IP targets for passthrough. The [Fargate example](pgwire-iam-authentication.md#private-fargate-deployment)
  covers certificate delivery, ACM export, security groups and client rollout.
- **Azure Container Apps** uses HTTP ingress targeting `8080`. Set
  `allowInsecure: false`. Set the HTTP ingress `external` value for the
  intended UI/API audience. Add a separate internal TCP mapping for pgwire.
  Mount the pgwire certificate and key as files on the Cassie container.
  [ACA ingress and additional TCP ports](https://learn.microsoft.com/en-us/azure/container-apps/ingress-how-to#use-other-tcp-ports)

For example, this ACA ingress fragment exposes the UI/API and keeps pgwire
inside the Container Apps environment.

```yaml
ingress:
  external: true
  transport: http
  targetPort: 8080
  allowInsecure: false
  additionalPortMappings:
    - external: false
      targetPort: 5432
      exposedPort: 5432
```

## Kubernetes

Use this layout on AKS, EKS, GKE or an on-premises cluster.

1. Point an HTTPS Gateway or Ingress at a REST `ClusterIP` Service on port
   `8080`. Configure an HTTP readiness probe on `/readyz`.
2. Create a separate pgwire `ClusterIP` Service on `5432`. Issue a certificate
   for the DNS name clients use, for example
   `cassie-pgwire.data.svc.cluster.local`. Mount the PEM chain and key from a
   Secret. For private VPC clients outside the cluster, GKE can use an internal
   passthrough Network Load Balancer for this Service. Keep the TLS exchange
   between the client and Cassie.
3. Use a CNI that enforces `NetworkPolicy`. Allow REST from the gateway data
   plane and pgwire from the application namespaces or pods that need it.
4. Follow the [storage configuration](environment-variables.md) for the selected
   backend. Verify that readiness returns after pod replacement before routing
   application traffic.

[Ingress](https://kubernetes.io/docs/concepts/services-networking/ingress/) ·
[Services](https://kubernetes.io/docs/concepts/services-networking/service/) ·
[GKE load-balancing options](https://cloud.google.com/kubernetes-engine/docs/concepts/about-load-balancing)

## Application identity

Clients can use a database login over verified TLS on any of these platforms.
For token-based authentication, use the token type Cassie is configured to trust.

| Runtime | Client login token |
| --- | --- |
| Fargate | Use the task IAM role and regional STS to get an outbound identity token for the Cassie audience. |
| ACA | Request an Entra app-only access token for the Cassie resource using the application's managed identity. |
| AKS | Use AKS Workload ID to exchange the projected Kubernetes token for an Entra app-only access token for the Cassie resource. |
| EKS | Use EKS Pod Identity or IRSA to obtain AWS role credentials. Use those credentials with regional STS to mint a token for the Cassie audience. |
| GKE | Obtain a Google-signed ID token as a configured Google service account for the Cassie audience. Bind that account's numeric ID. |
| On-premises Kubernetes | Use a projected, pod-bound ServiceAccount token for a dedicated Cassie audience when the cluster issuer and HTTPS signing keys are explicitly configured. |

The [workload authentication guide](pgwire-iam-authentication.md) describes
issuer configuration and SQL role bindings. Cloud-issued tokens are distinct
from projected Kubernetes tokens used upstream to obtain cloud credentials.
Inject the token through the driver's password field when the pool opens a
physical connection. Use a fresh token when needed.

[AKS Workload ID](https://learn.microsoft.com/en-us/azure/aks/workload-identity-overview) ·
[EKS Pod Identity and IRSA](https://docs.aws.amazon.com/eks/latest/userguide/pod-id-how-it-works.html) ·
[Google Cloud ID tokens](https://cloud.google.com/docs/authentication/get-id-token) ·
[Kubernetes projected tokens](https://kubernetes.io/docs/concepts/security/service-accounts/)

Standard Cloud Run service ingress carries HTTP and gRPC. Use GKE for
deployments that need a native pgwire endpoint.
[Cloud Run container contract](https://cloud.google.com/run/docs/container-contract)

## Telemetry

Enable opt-in OTLP gRPC traces with `OTEL_ENABLED=true` and point Cassie at
an OpenTelemetry Collector. Collect container logs through the platform log
pipeline or a Collector log receiver. The authenticated `/metrics` endpoint returns JSON
diagnostics. See [OpenTelemetry collection](local-diagnostics-contract.md#opentelemetry-collection)
for the available signals and how to forward them.

## Deployment verification

Check the HTTPS readiness endpoint and secure browser cookies. From a database
client, verify that `sslmode=verify-full` works with the expected CA and DNS
name, and fails with an incorrect name or CA. Confirm that a plaintext pgwire
connection from another pod or task is rejected. Exercise an allowed database
operation and an authorization denial, then reconnect with a fresh token and
repeat after a server task replacement. Record the image and platform
configuration. Live qualification is deferred.
