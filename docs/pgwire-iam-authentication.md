# Cloud workload authentication for pgwire

## AWS IAM

Cassie uses AWS IAM outbound identity federation. A workload requests a
short-lived token from regional STS using the credentials already available to
its AWS role. The deployment uses a dedicated audience. Cassie service role
grants remain managed through the Cassie database, schema, and table privileges.

The implementation uses a trust file selected with
`CASSIE_PGWIRE_AWS_IAM_TRUST_FILE`. Its JSON object declares the deployment
`audience`, an optional `max_token_lifetime_seconds` (default 300), and
`accounts`. Each account declares a 12-digit `account_id`, its AWS HTTPS
`issuer`, and allowed `algorithms` chosen from `RS256` and `ES384`. Cassie
derives the same-host `/.well-known/jwks.json` endpoint from that issuer.
The verifier requires the ordinary AWS identity subject, its exact IAM role ARN,
the matching AWS account and requesting principal, and one matching audience.
The selected issuer format covers commercial AWS account endpoints under
`tokens.sts.global.api.aws`. The server requires a pgwire TLS certificate and
key plus the existing root password before enabling IAM.

The customer ECS deployment remains unqualified for AWS-issued token login and
live ACM rotation. The maintainer withdrew the ECS verification and closed
the issue as **Not planned**. [#1567](https://github.com/cntryl/cassie/issues/1567) · [Production Readiness](production-readiness.md#remaining-deployment-evidence)

The pgwire selector is the nonsecret startup username
`cassie_aws_iam`. The token goes in the driver's password field over a
certificate-verified TLS connection and specifies the target database
explicitly. The selector is reserved while IAM
authentication is configured. The session's actual user is the bound Cassie
role. Provision service roles with `CREATE ROLE service EXTERNAL LOGIN`, then
add a binding through `ALTER ROLE service BIND AWS IAM ROLE 'role ARN' ISSUER 'issuer URL'`.
The corresponding `UNBIND` operation removes the exact binding. Grant
database, schema and table privileges as for any other non-admin role.
Dropping the role retires its bindings. Cassie checks the role object ID and
binding identity on later commands, including when a driver resumes a
suspended result. Revocation or replacement does not carry authority into
a different role. Removing the binding also releases the suspended portal.
An ordinary table grant change applies to newly admitted queries. Resuming an
already materialized result follows the original statement admission and
snapshot. Existing password logins retain their password flow.

On Fargate, assign the calling application task an IAM task role authorized to
request the token. The ECS task execution role serves the container platform,
and the Cassie task storage role grants its storage access. Allow the
application task to reach regional STS and the Cassie task to reach the
configured issuer JWKS endpoint. Connect the application to the Cassie service
DNS name covered by the pgwire TLS certificate.

### Private Fargate deployment

Expose the Cassie pgwire port on the task's private network interface. Register
the service in an AWS Cloud Map private DNS namespace, for example
`cassie.db.internal`, and allow the calling application's security group to
reach that port. In Cassie, set `CASSIE_PGWIRE_TLS_CERT_FILE` and
`CASSIE_PGWIRE_TLS_KEY_FILE` to the mounted PEM certificate chain and private
key. Include the client-facing DNS name in the certificate's subject
alternative names. Mount the private CA's public root certificate read-only in
the application task. Keep the Cassie server private key in the Cassie task.
[ECS service discovery](https://docs.aws.amazon.com/AmazonECS/latest/developerguide/service-discovery.html)

For a private DNS name, ACM can issue a certificate through AWS Private CA.
Export the chain and private key, decrypt the key only when staging it into
the Cassie task, and keep the files private to that task. If you use a DNS
name under a public domain you control, an exportable ACM public certificate
is another option even when the service resolves privately. ACM renews
eligible certificates. Your deployment must export and install the renewed
files. Cassie loads changed files without a restart, and it can also
[fetch the certificate from ACM itself](tls-acm-source.md). [Private certificate export](https://docs.aws.amazon.com/acm/latest/userguide/export-private.html) ·
[Exportable public certificates](https://docs.aws.amazon.com/acm/latest/userguide/acm-exportable-certificates.html)

For libpq clients, set the following connection options and supply the
short-lived workload token through the driver's password field.

```sh
export PGHOST=cassie.db.internal
export PGPORT=5432
export PGDATABASE=app
export PGUSER=cassie_workload
export PGSSLMODE=verify-full
export PGSSLROOTCERT=/run/cassie-ca/root.pem
```

Use `cassie_aws_iam` as the startup user when deploying the legacy AWS-only
trust-file configuration. If the service needs a stable load-balanced address,
use an internal Network Load Balancer with a TCP listener and TCP target
group. This passes PostgreSQL's TLS negotiation through to Cassie, which
presents the certificate for the private DNS name the client uses. Keep an
Application Load Balancer on the separate REST and Admin UI path. Use an
HTTPS listener with an HTTP target group in the VPC and set
`CASSIE_REST_EXTERNAL_HTTPS=true`. Restrict that target port to the ALB
security group. The ALB cannot transport the native pgwire exchange. Direct
pgwire connections without TLS cannot use workload-token logins.
[ECS load balancing](https://docs.aws.amazon.com/AmazonECS/latest/developerguide/service-load-balancing.html)

Set these variables on the Cassie task for native pgwire TLS and an ALB HTTP
target. Supply the root password and workload trust separately through your
deployment configuration. Leave the REST certificate, REST key, and global
`CASSIE_ALLOW_INSECURE_NON_LOOPBACK_LISTEN` override unset.

```sh
CASSIE_PGWIRE_LISTEN=0.0.0.0:5432
CASSIE_PGWIRE_TLS_CERT_FILE=/run/cassie/tls/chain.pem
CASSIE_PGWIRE_TLS_KEY_FILE=/run/cassie/tls/key.pem
CASSIE_REST_LISTEN=0.0.0.0:8080
CASSIE_REST_EXTERNAL_HTTPS=true
```

Use `/readyz` for the ALB target health check. Verify the REST path with
`curl --fail https://admin.example.com/readyz`. From an application task with
the libpq settings above, run `psql -c 'SELECT current_user;'` and supply a
fresh workload token through the password prompt.

If the deployment already uses the global insecure listener override for
plaintext pgwire clients, keep it temporarily while adding the native pgwire
PEM pair. Roll the application clients to `verify-full` and verify fresh
connections before removing the override. Keep
`CASSIE_REST_EXTERNAL_HTTPS=true` during that final task rollout. With the global
override removed, new non-loopback pgwire connections must negotiate TLS.
Rotate the server certificate by replacing the PEM files. Cassie checks the new
pair and uses it for new connections; existing connections continue. Only a
certificate passed inline through the environment needs a new task. When rotating the CA,
distribute the new trust root to clients before switching the server certificate.

A pool should acquire a fresh regional STS token when it opens a physical
connection, using a current valid token only until its expiry. Configure
the client to verify the server certificate and hostname (for libpq use
`sslmode=verify-full` and a trusted root). The issuer's key cache has a
five-minute lifetime and limits unknown-key refreshes per account to one
attempt in 15 seconds. Fetches use a two-second timeout, a 64 KiB response
limit, at most 32 keys, HTTPS to the configured issuer and disabled redirects. Restrict AWS
`sts:GetWebIdentityToken` to the deployment audience, ordinary
`AWSIdentity` subjects and the required lifetime. Enable outbound identity
federation in each issuing account. The server receives role proof and uses
public keys for verification. Its S3 credentials are independent.

[AWS setup](https://docs.aws.amazon.com/IAM/latest/UserGuide/id_roles_providers_outbound_getting_started.html) · [AWS STS API](https://docs.aws.amazon.com/STS/latest/APIReference/API_GetWebIdentityToken.html) · [AWS claims](https://docs.aws.amazon.com/IAM/latest/UserGuide/id_roles_providers_outbound_token_claims.html)

## Azure and Google Cloud workload identity

Set `CASSIE_PGWIRE_WORKLOAD_TRUST_FILE` to a JSON trust file to enable
`cassie_workload`. Choose one trust source per server. The new file
can include the AWS `audience` and `accounts` settings alongside Azure and Google
Cloud. AWS clients can use either selector when their account is configured in
the workload trust file. Each provider verifies its own configured audience.

An Azure and Google Cloud trust file can look like this.

```json
{
  "azure": [
    {
      "tenant_id": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
      "token_version": "2.0",
      "audience": "00000000-1111-2222-3333-444444444444"
    }
  ],
  "google": {"audience": "https://cassie.example/google"}
}
```

For Azure, register a Cassie resource application in Microsoft Entra ID.
Configure its access-token version and the `idtyp` optional access-token claim
so managed identity tokens carry `idtyp=app`. Request a token for the registered
resource using the platform's managed identity credential. In the trust file,
set `audience` to the exact access-token audience, the resource application's
client ID for v2 tokens and its resource application ID URI for the illustrated
v1 form. The issuer is
`https://login.microsoftonline.com/<tenant_id>/v2.0` for v2 tokens or
`https://sts.windows.net/<tenant_id>/` for v1 tokens. Use the managed identity's
tenant-local object ID as the binding subject.

For Google Cloud, request a Google-signed ID token for the configured audience
from the attached service account using the workload platform's metadata server.
Use the service account's numeric unique ID as the binding subject and
`https://accounts.google.com` as the issuer.

Create an external login and bind the exact subject and issuer to it. For example
these statements grant distinct application identities their own Cassie roles.

```sql
CREATE ROLE azure_service EXTERNAL LOGIN;
ALTER ROLE azure_service BIND WORKLOAD IDENTITY 'ffffffff-bbbb-cccc-dddd-aaaaaaaaaaaa'
  ISSUER 'https://login.microsoftonline.com/aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee/v2.0';

CREATE ROLE google_service EXTERNAL LOGIN;
ALTER ROLE google_service BIND WORKLOAD IDENTITY '112010400000000710080'
  ISSUER 'https://accounts.google.com';
```

The same `BIND WORKLOAD IDENTITY` form also accepts an AWS IAM role ARN and its
issuer. AWS clients can continue using existing `BIND AWS IAM ROLE` bindings.
Grant each Cassie role its required privileges and connect over certificate-
verified TLS with the target database, startup username `cassie_workload`, and
the short-lived token in the password field. Run `SELECT current_user;` to verify
the mapping. Use `UNBIND WORKLOAD IDENTITY` with the same subject and issuer to
revoke the binding. Cassie then denies subsequent statements under that binding.

## Flat environment settings

For simple deployments, configure one AWS account, one Azure tenant, and/or
one Google Cloud audience without a JSON file. Leave both trust-file variables
unset. Every configured provider uses the same pgwire TLS requirements and SQL
role bindings shown above. For example, these variables enable all three
providers for a single server.

```sh
export CASSIE_PGWIRE_AWS_IAM_ACCOUNT_ID=123456789012
export CASSIE_PGWIRE_AWS_IAM_ISSUER=https://example.tokens.sts.global.api.aws
export CASSIE_PGWIRE_AWS_IAM_AUDIENCE=https://cassie.example/aws
export CASSIE_PGWIRE_AZURE_TENANT_ID=aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee
export CASSIE_PGWIRE_AZURE_AUDIENCE=00000000-1111-2222-3333-444444444444
export CASSIE_PGWIRE_GOOGLE_AUDIENCE=https://cassie.example/google
```

Set `CASSIE_PGWIRE_AZURE_TOKEN_VERSION=1.0` for v1 access tokens. Azure defaults
to v2. AWS permits `RS256,ES384` and a 300-second maximum lifetime by default.
Use `CASSIE_PGWIRE_AWS_IAM_ALGORITHMS` and
`CASSIE_PGWIRE_AWS_IAM_MAX_TOKEN_LIFETIME_SECONDS` to restrict that trust.
Use the JSON workload trust file for multiple AWS accounts or Azure tenants.

[Microsoft Entra claims validation](https://learn.microsoft.com/en-us/entra/identity-platform/claims-validation) · [Google Cloud service account ID tokens](https://cloud.google.com/docs/authentication/token-types#service-account-id-tokens)

## Kubernetes projected ServiceAccount tokens

Configure a trusted cluster in the JSON workload trust file. Use the exact
issuer from the cluster's ServiceAccount issuer discovery document and copy
its HTTPS JWKS URL. The JWKS host can differ from the issuer host. Make the key
set reachable from the Cassie container without request authentication. Cassie
fetches keys only from the configured URL and verifies the HTTPS certificate.
For a private JWKS endpoint, install its CA in the Cassie container's system
trust store. Cluster signing keys must use RS256 or ES384. Use a distinct issuer
per cluster and a dedicated audience for Cassie. The Kubernetes settings can
coexist with the cloud providers above.

```json
{
  "kubernetes": [
    {
      "issuer": "https://cluster.example.com",
      "jwks_url": "https://cluster.example.com/openid/v1/jwks",
      "audience": "https://cassie.example.com/kubernetes"
    }
  ]
}
```

Set the pod's `serviceAccountName` to the intended ServiceAccount. Project a
token for the exact Cassie audience with a `serviceAccountToken` volume source
and set `expirationSeconds` to 600 through 3600. Mount the volume read-only and
reread the token file when opening each physical connection so the client
picks up the kubelet's rotations. Connect with `cassie_workload`, send the
token in the password field, and use certificate-verified pgwire TLS.

```sql
CREATE ROLE k8s_projection EXTERNAL LOGIN;
ALTER ROLE k8s_projection BIND WORKLOAD IDENTITY
  'system:serviceaccount:apps:projection-reader' ISSUER 'https://cluster.example.com';
```

Cassie verifies the signed pod and ServiceAccount claims offline and uses the
exact issuer and ServiceAccount subject for authorization. Deleting a Kubernetes
object can leave its token eligible for fresh connections until expiration.
Established sessions retain the Cassie binding until they end or the binding
is revoked. Use `UNBIND WORKLOAD IDENTITY` to revoke authority for subsequent
statements. A recreated ServiceAccount with the same name and namespace has
the same binding subject.

[Kubernetes bound ServiceAccount tokens](https://kubernetes.io/docs/reference/access-authn-authz/service-accounts-admin/#bound-service-account-tokens) · [Projected token volumes](https://kubernetes.io/docs/concepts/storage/projected-volumes/#serviceaccounttoken) · [Issuer discovery](https://kubernetes.io/docs/tasks/configure-pod-container/configure-service-account/#service-account-issuer-discovery)
