use std::borrow::Cow;
use std::sync::Arc;

use rustls::crypto::CryptoProvider;
use rustls::pki_types::{pem, CertificateDer, PrivateKeyDer};
use rustls::server::ParsedCertificate;
use rustls::sign::CertifiedKey;
use rustls::{ConfigBuilder, Error, InconsistentKeys, ServerConfig, WantsVerifier};
use x509_parser::certificate::X509CertificateParser;
use x509_parser::nom::Parser;

mod acm;
mod expiry;
mod file;

pub(crate) use acm::load_acm_tls;
pub(crate) use expiry::{ActiveIdentity, ExpiryObserver, ServerTls, ValidatedIdentity};
pub(crate) use file::{load_file_tls, PGWIRE_FILE_SETTINGS, REST_FILE_SETTINGS};

fn process_crypto_provider() -> Arc<CryptoProvider> {
    if CryptoProvider::get_default().is_none() {
        // AWS-LC is the compiled default. Re-read the process choice if a
        // concurrent installer won before our default could be installed.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }
    Arc::clone(CryptoProvider::get_default().expect("process TLS crypto provider"))
}

pub(crate) fn server_config_builder() -> ConfigBuilder<ServerConfig, WantsVerifier> {
    ServerConfig::builder_with_provider(process_crypto_provider())
        .with_safe_default_protocol_versions()
        .expect("process TLS provider supports safe default protocols")
}

#[cfg(test)]
pub(crate) fn client_config_builder() -> ConfigBuilder<rustls::ClientConfig, WantsVerifier> {
    rustls::ClientConfig::builder_with_provider(process_crypto_provider())
        .with_safe_default_protocol_versions()
        .expect("process TLS provider supports safe default protocols")
}

struct BlockingValidation<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for BlockingValidation<T> {
    fn drop(&mut self) {
        // Tokio can abort queued blocking work. Already running work may
        // finish, and its publication still checks listener ownership.
        self.0.abort();
    }
}

pub(crate) fn pem_error_detail(error: &pem::Error) -> Cow<'static, str> {
    Cow::Borrowed(match error {
        pem::Error::MissingSectionEnd { .. } => "missing PEM section end marker",
        pem::Error::IllegalSectionStart { .. } => "malformed PEM section header",
        pem::Error::Base64Decode(_) => "invalid PEM base64",
        pem::Error::Io(error) => return Cow::Owned(format!("PEM read failed ({})", error.kind())),
        pem::Error::NoItemsFound => "matching PEM section missing",
        pem::Error::SectionTooLarge => "PEM section exceeds the allowed size",
        _ => "invalid PEM data",
    })
}

pub(crate) fn stage_identity(
    certificates: Vec<CertificateDer<'static>>,
    private_key: &PrivateKeyDer<'_>,
) -> Result<ValidatedIdentity, &'static str> {
    for certificate in &certificates {
        ParsedCertificate::try_from(certificate)
            .map_err(|_| "certificate chain contains invalid DER")?;
    }
    let leaf = certificates.first().ok_or("certificate chain is empty")?;
    let (_, leaf) = X509CertificateParser::new()
        .with_deep_parse_extensions(false)
        .parse(leaf.as_ref())
        .map_err(|_| "leaf certificate expiry could not be read")?;
    let validity = leaf.validity();
    let not_before = validity
        .not_before
        .to_datetime()
        .to_offset(time::UtcOffset::UTC);
    let expires_at = validity
        .not_after
        .to_datetime()
        .to_offset(time::UtcOffset::UTC);
    // Load the signing key from a borrowed DER buffer so a decrypted ACM
    // SecretDocument can erase its temporary plaintext after staging.
    let signing_key = rustls::crypto::aws_lc_rs::sign::any_supported_type(private_key)
        .map_err(|_| "certificate or private key could not be loaded")?;
    let key = CertifiedKey::new(certificates, signing_key);
    match key.keys_match() {
        Ok(()) | Err(Error::InconsistentKeys(InconsistentKeys::Unknown)) => {}
        Err(Error::InconsistentKeys(_)) => {
            return Err("certificate does not match the private key")
        }
        Err(_) => return Err("certificate or private key could not be loaded"),
    }
    Ok(ValidatedIdentity {
        key: Arc::new(key),
        not_before,
        expires_at,
    })
}

#[cfg(test)]
mod tests;
