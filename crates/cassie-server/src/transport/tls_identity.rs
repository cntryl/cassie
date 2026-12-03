use std::borrow::Cow;

use rustls::pki_types::{pem, CertificateDer, PrivateKeyDer};
use rustls::server::ParsedCertificate;
use rustls::sign::CertifiedKey;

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

pub(crate) fn certified_key(
    certificates: Vec<CertificateDer<'static>>,
    private_key: PrivateKeyDer<'static>,
) -> Result<CertifiedKey, &'static str> {
    for certificate in &certificates {
        ParsedCertificate::try_from(certificate)
            .map_err(|_| "certificate chain contains invalid DER")?;
    }
    CertifiedKey::from_der(
        certificates,
        private_key,
        &rustls::crypto::aws_lc_rs::default_provider(),
    )
    .map_err(|error| match error {
        rustls::Error::InconsistentKeys(_) => "certificate does not match the private key",
        _ => "certificate or private key could not be loaded",
    })
}

#[cfg(test)]
mod tests;
