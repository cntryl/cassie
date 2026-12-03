# TLS identities from AWS Certificate Manager

Cassie can terminate pgwire or REST TLS with an exportable ACM certificate.
Set `CASSIE_PGWIRE_TLS_ACM_CERT_ARN` or `CASSIE_REST_TLS_ACM_CERT_ARN` for the
listener you want to configure. For that listener, leave the TLS file and PEM
settings unset. Clients verify the served certificate as usual. The existing
workload-token authentication settings also apply.

Cassie uses the region named in the ARN to select the ACM endpoint. The AWS SDK
uses the deployment's ambient credentials. The AWS identity needs
`acm:ExportCertificate` on the configured certificate, and the task needs HTTPS
network access to the regional ACM endpoint and access to its configured
credential source. An ACM public certificate must be created with export
enabled. [AWS ExportCertificate](https://docs.aws.amazon.com/acm/latest/APIReference/API_ExportCertificate.html)

An ECS Fargate task can use its task role and set the certificate ARN in its
Cassie container settings. This fragment assumes `cassie-task-role` is the
application's task role.

```json
{
  "taskRoleArn": "arn:aws:iam::123456789012:role/cassie-task-role",
  "containerDefinitions": [
    {
      "name": "cassie",
      "environment": [
        { "name": "CASSIE_PGWIRE_LISTEN", "value": "0.0.0.0:5432" },
        {
          "name": "CASSIE_PGWIRE_TLS_ACM_CERT_ARN",
          "value": "arn:aws:acm:us-east-1:123456789012:certificate/12345678-1234-1234-1234-123456789012"
        }
      ]
    }
  ]
}
```

Supply `CASSIE_ROOT_PASSWORD` from the task's existing secret
configuration. No init container or mounted certificate key is required.
Attach a policy scoped to the configured ARN to the **task role**.

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Effect": "Allow",
      "Action": "acm:ExportCertificate",
      "Resource": "arn:aws:acm:us-east-1:123456789012:certificate/12345678-1234-1234-1234-123456789012"
    }
  ]
}
```

The listener validates an export before serving. The leaf certificate must be
within its validity window when first loaded or installed after a refresh.
Cassie uses UTC and accepts a certificate from `notBefore` up to, but excluding,
`notAfter`. Each export uses a fresh passphrase. The encrypted PKCS #8 key is
decrypted in memory. After startup
Cassie exports again after each configured listener refresh interval. The
export runs outside the handshake path, including when the listener is idle.
On failure, Cassie logs a safe error category, retains the last valid
certificate and its expiry, and tries again at the next interval. New full
TLS handshakes see a successfully refreshed identity. Established sessions
continue on their original TLS connections.

Cassie disables SDK tracing while configuring the client and polling an export
to keep serialized credentials and certificate data out of caller diagnostics.
Validation checks the service's documented response member limits before
decoding PEM or decrypting the key.

Live ACM export, renewal and Fargate qualification are pending. The local
counterpart uses synthetic credentials and an isolated endpoint fixture.
