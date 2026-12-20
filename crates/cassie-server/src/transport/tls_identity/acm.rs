use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use aws_sdk_acm::config::Region;
use aws_sdk_acm::operation::export_certificate::ExportCertificateOutput;
use aws_sdk_acm::primitives::Blob;
use aws_sdk_acm::Client;
use pkcs8::pkcs5::pbes2::{EncryptionScheme, Pbkdf2Prf};
use pkcs8::{EncryptedPrivateKeyInfoRef, SecretDocument};
use ring::rand::{SecureRandom as _, SystemRandom};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use time::OffsetDateTime;
use tracing::dispatcher::Dispatch;
use tracing::instrument::WithSubscriber as _;
use zeroize::Zeroizing;

use super::{
    server_config_builder, stage_identity, ActiveIdentity, BlockingValidation, ServerTls,
    ValidatedIdentity,
};
use cassie_runtime::CassieError;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_PBKDF2_ITERATIONS: u32 = 1_000_000;
const MAX_CERTIFICATE_BYTES: usize = 32_768;
const MAX_CHAIN_BYTES: usize = 2_097_152;
const MAX_ENCRYPTED_KEY_BYTES: usize = 524_288;

pub(crate) async fn load_acm_tls(
    protocol: &'static str,
    arn: &str,
    refresh_interval_ms: u64,
) -> Result<ServerTls, CassieError> {
    // Keep the SDK's startup state out of the enclosing listener futures.
    Box::pin(load_acm_identity(protocol, arn, refresh_interval_ms)).await
}

async fn load_acm_identity(
    protocol: &'static str,
    arn: &str,
    refresh_interval_ms: u64,
) -> Result<ServerTls, CassieError> {
    let region = crate::config::acm_certificate_region(arn).ok_or_else(|| {
        CassieError::Execution(format!(
            "{protocol} TLS requires a valid ACM certificate ARN"
        ))
    })?;
    let client = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let config = aws_config::defaults(aws_config::BehaviorVersion::latest())
            .region(Region::new(region.to_owned()))
            .load()
            .await;
        let mut builder = aws_sdk_acm::config::Builder::from(&config);
        // Always use the service endpoint resolved for the ARN's region.
        builder.set_endpoint_url(None);
        Client::from_conf(builder.build())
    })
    .with_subscriber(Dispatch::none())
    .await
    .map_err(|_| CassieError::Execution(format!("{protocol} TLS ACM SDK setup timed out")))?;
    let source = AcmSource {
        client,
        arn: arn.to_owned(),
        clock: OffsetDateTime::now_utc,
    };
    source
        .load(protocol, Duration::from_millis(refresh_interval_ms.max(1)))
        .await
        .map_err(|error| {
            CassieError::Execution(format!("{protocol} TLS ACM startup export failed: {error}"))
        })
}

#[derive(Debug, thiserror::Error)]
pub(super) enum AcmError {
    #[error("could not generate an export passphrase")]
    Random,
    #[error("export request timed out")]
    Timeout,
    #[error("ACM ExportCertificate failed")]
    Export,
    #[error("ACM export lacks a valid certificate chain")]
    Certificate,
    #[error("ACM export exceeded a certificate or encrypted key size limit")]
    ResponseLimit,
    #[error("ACM export private key is missing or cannot be decrypted")]
    EncryptedKey,
    #[error("exported certificate and key failed TLS identity validation")]
    Identity,
    #[error("ACM export leaf certificate is outside its UTC validity window")]
    Validity,
}

#[cfg_attr(test, derive(Clone))]
struct AcmSource {
    client: Client,
    arn: String,
    clock: fn() -> OffsetDateTime,
}

impl AcmSource {
    async fn load(self, protocol: &'static str, interval: Duration) -> Result<ServerTls, AcmError> {
        let validated = self.export().await?;
        if !validated.is_valid_at((self.clock)()) {
            return Err(AcmError::Validity);
        }
        let identity = Arc::new(ActiveIdentity::new(protocol, validated));
        let config = server_config_builder()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(AcmResolver(Arc::clone(&identity))));
        Ok(ServerTls::new(config, identity).with_acm(AcmRefresh {
            source: self,
            protocol,
            interval,
        }))
    }

    async fn export(&self) -> Result<ValidatedIdentity, AcmError> {
        let passphrase = export_passphrase()?;
        // Smithy TRACE can format serialized bodies. Scope silence to the SDK
        // polls, so Cassie's fixed diagnostics still reach the caller.
        let output = tokio::time::timeout(REQUEST_TIMEOUT, async {
            self.client
                .export_certificate()
                .certificate_arn(self.arn.as_str())
                .passphrase(Blob::new(passphrase.to_vec()))
                .send()
                .await
        })
        .with_subscriber(Dispatch::none())
        .await
        .map_err(|_| AcmError::Timeout)?
        .map_err(|_| AcmError::Export)?;
        let mut validation = BlockingValidation(tokio::task::spawn_blocking(move || {
            validate_export(&output, &passphrase[..])
        }));
        (&mut validation.0).await.map_err(|_| AcmError::Identity)?
    }

    async fn refresh(&self, active: &ActiveIdentity) -> Result<(), AcmError> {
        let identity = self.export().await?;
        active.install_managed(identity, self.clock)
    }
}

fn export_passphrase() -> Result<Zeroizing<[u8; 64]>, AcmError> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut entropy = Zeroizing::new([0_u8; 32]);
    SystemRandom::new()
        .fill(&mut entropy[..])
        .map_err(|_| AcmError::Random)?;
    let mut passphrase = Zeroizing::new([0_u8; 64]);
    let (pairs, _) = passphrase.as_chunks_mut::<2>();
    for (source, pair) in entropy.iter().zip(pairs) {
        pair[0] = HEX[usize::from(source >> 4)];
        pair[1] = HEX[usize::from(source & 0x0f)];
    }
    Ok(passphrase)
}

fn validate_export(
    output: &ExportCertificateOutput,
    passphrase: &[u8],
) -> Result<ValidatedIdentity, AcmError> {
    let leaf = output.certificate().ok_or(AcmError::Certificate)?;
    let chain = output.certificate_chain().ok_or(AcmError::Certificate)?;
    let pem = output.private_key().ok_or(AcmError::EncryptedKey)?;
    if leaf.len() > MAX_CERTIFICATE_BYTES
        || chain.len() > MAX_CHAIN_BYTES
        || pem.len() > MAX_ENCRYPTED_KEY_BYTES
    {
        return Err(AcmError::ResponseLimit);
    }
    let mut certificates = CertificateDer::pem_slice_iter(leaf.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| AcmError::Certificate)?;
    if certificates.len() != 1 {
        return Err(AcmError::Certificate);
    }
    for certificate in CertificateDer::pem_slice_iter(chain.as_bytes()) {
        certificates.push(certificate.map_err(|_| AcmError::Certificate)?);
    }
    if certificates.len() == 1 {
        return Err(AcmError::Certificate);
    }
    let private_key = decrypt_aws_key(pem, passphrase)?;
    let private_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(private_key.as_bytes()));
    stage_identity(certificates, &private_key).map_err(|_| AcmError::Identity)
}

fn decrypt_aws_key(pem: &str, passphrase: &[u8]) -> Result<SecretDocument, AcmError> {
    if !pem.starts_with("-----BEGIN ENCRYPTED PRIVATE KEY-----") {
        return Err(AcmError::EncryptedKey);
    }
    let (label, doc) = SecretDocument::from_pem(pem).map_err(|_| AcmError::EncryptedKey)?;
    if label != "ENCRYPTED PRIVATE KEY" {
        return Err(AcmError::EncryptedKey);
    }
    let key =
        EncryptedPrivateKeyInfoRef::try_from(doc.as_bytes()).map_err(|_| AcmError::EncryptedKey)?;
    let parameters = key
        .encryption_algorithm
        .pbes2()
        .ok_or(AcmError::EncryptedKey)?;
    let kdf = parameters.kdf.pbkdf2().ok_or(AcmError::EncryptedKey)?;
    if !matches!(parameters.encryption, EncryptionScheme::Aes256Cbc { .. })
        || !matches!(kdf.prf, Pbkdf2Prf::HmacWithSha1 | Pbkdf2Prf::HmacWithSha256)
        || !(1..=MAX_PBKDF2_ITERATIONS).contains(&kdf.iteration_count)
    {
        return Err(AcmError::EncryptedKey);
    }
    key.decrypt(passphrase).map_err(|_| AcmError::EncryptedKey)
}

struct AcmResolver(Arc<ActiveIdentity>);

impl fmt::Debug for AcmResolver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AcmResolver")
            .finish_non_exhaustive()
    }
}

impl ResolvesServerCert for AcmResolver {
    fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.key())
    }
}

pub(super) struct AcmRefresh {
    source: AcmSource,
    protocol: &'static str,
    interval: Duration,
}

impl AcmRefresh {
    pub(super) fn spawn(self, active: Arc<ActiveIdentity>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(self.interval).await;
                if let Err(error) = self.source.refresh(&active).await {
                    tracing::warn!(target: "cassie::tls", protocol = self.protocol, %error, "TLS ACM refresh failed");
                }
            }
        })
    }
}

#[cfg(test)]
mod tests;
