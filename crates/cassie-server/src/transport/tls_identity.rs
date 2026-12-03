use std::borrow::Cow;
use std::sync::Arc;

use rustls::pki_types::{pem, CertificateDer, PrivateKeyDer};
use rustls::server::ParsedCertificate;
use rustls::sign::CertifiedKey;
use x509_parser::certificate::X509CertificateParser;
use x509_parser::nom::Parser;

mod expiry;

pub(crate) use expiry::{ActiveIdentity, ExpiryObserver, ServerTls, ValidatedIdentity};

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
    private_key: PrivateKeyDer<'static>,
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
    let expires_at = leaf
        .validity()
        .not_after
        .to_datetime()
        .to_offset(time::UtcOffset::UTC);
    let key = CertifiedKey::from_der(
        certificates,
        private_key,
        &rustls::crypto::aws_lc_rs::default_provider(),
    )
    .map_err(|error| match error {
        rustls::Error::InconsistentKeys(_) => "certificate does not match the private key",
        _ => "certificate or private key could not be loaded",
    })?;
    Ok(ValidatedIdentity {
        key: Arc::new(key),
        expires_at,
    })
}

#[cfg(test)]
mod tests;
