use std::fmt;
use std::fs::File;
use std::io::ErrorKind;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime};

use rustls::pki_types::pem::PemObject;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::ServerConfig;

use crate::app::CassieError;
use crate::transport::tls_identity::{certified_key, pem_error_detail};

const CERTIFICATE_FILE_SETTING: &str = "CASSIE_REST_TLS_CERT_FILE";
const KEY_FILE_SETTING: &str = "CASSIE_REST_TLS_KEY_FILE";

pub(crate) fn load_server_config(
    certificate_file: Option<&str>,
    key_file: Option<&str>,
    certificate_pem: Option<&str>,
    key_pem: Option<&str>,
    refresh_interval_ms: u64,
) -> Result<Option<Arc<ServerConfig>>, CassieError> {
    if certificate_pem.is_some() || key_pem.is_some() {
        let (Some(certificate_pem), Some(key_pem)) = (certificate_pem, key_pem) else {
            return Err(CassieError::Execution(
                "REST TLS certificate and key PEM values must be configured together".to_string(),
            ));
        };
        return build_pem_server_config(certificate_pem, key_pem, refresh_interval_ms);
    }
    let (Some(certificate_file), Some(key_file)) = (certificate_file, key_file) else {
        return Ok(None);
    };

    let certificates = read_certificates(certificate_file)?;
    let private_key = read_private_key(key_file)?;
    let certified_key = certified_key(certificates, private_key)
        .map_err(|error| CassieError::Execution(format!("invalid REST TLS identity: {error}")))?;
    let resolver = Arc::new(ReloadingFileResolver {
        certificate_file: certificate_file.to_string(),
        key_file: key_file.to_string(),
        certified_key: RwLock::new(Arc::new(certified_key)),
        refresh_at: RwLock::new(SystemTime::UNIX_EPOCH),
        refresh_interval: Duration::from_millis(refresh_interval_ms),
        refresh_gate: Mutex::new(()),
    });
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_cert_resolver(resolver);
    Ok(Some(Arc::new(config)))
}

fn build_pem_server_config(
    certificate_pem: &str,
    key_pem: &str,
    refresh_interval_ms: u64,
) -> Result<Option<Arc<ServerConfig>>, CassieError> {
    let certified_key = certified_key_from_pem(certificate_pem, key_pem)?;
    let resolver = Arc::new(ReloadingPemResolver {
        certificate_pem: certificate_pem.to_string(),
        key_pem: key_pem.to_string(),
        certified_key: RwLock::new(Arc::new(certified_key)),
        refresh_at: RwLock::new(SystemTime::UNIX_EPOCH),
        refresh_interval: Duration::from_millis(refresh_interval_ms),
        refresh_gate: Mutex::new(()),
    });
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_cert_resolver(resolver);
    Ok(Some(Arc::new(config)))
}

fn certified_key_from_pem(
    certificate_pem: &str,
    key_pem: &str,
) -> Result<CertifiedKey, CassieError> {
    let certificates =
        rustls::pki_types::CertificateDer::pem_slice_iter(certificate_pem.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| {
                CassieError::Execution(format!(
                    "invalid REST TLS certificate PEM: {}",
                    pem_error_detail(&error)
                ))
            })?;
    if certificates.is_empty() {
        return Err(CassieError::Execution(
            "REST TLS certificate PEM contains no certificates".to_string(),
        ));
    }
    let private_key = rustls::pki_types::PrivateKeyDer::from_pem_slice(key_pem.as_bytes())
        .map_err(|error| {
            CassieError::Execution(format!(
                "invalid REST TLS private key PEM: {}",
                pem_error_detail(&error)
            ))
        })?;
    certified_key(certificates, private_key)
        .map_err(|error| CassieError::Execution(format!("invalid REST TLS identity: {error}")))
}

fn read_certificates(
    path: &str,
) -> Result<Vec<rustls::pki_types::CertificateDer<'static>>, CassieError> {
    let file = File::open(path)
        .map_err(|error| tls_file_error("certificate", CERTIFICATE_FILE_SETTING, &error))?;
    let certificates = rustls::pki_types::CertificateDer::pem_reader_iter(file)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            CassieError::Execution(format!(
                "invalid REST TLS certificate file ({CERTIFICATE_FILE_SETTING}): {}",
                pem_error_detail(&error)
            ))
        })?;
    if certificates.is_empty() {
        return Err(CassieError::Execution(format!(
            "REST TLS certificate file ({CERTIFICATE_FILE_SETTING}) contains no certificates"
        )));
    }
    Ok(certificates)
}

fn read_private_key(path: &str) -> Result<rustls::pki_types::PrivateKeyDer<'static>, CassieError> {
    let file = File::open(path)
        .map_err(|error| tls_file_error("private key", KEY_FILE_SETTING, &error))?;
    rustls::pki_types::PrivateKeyDer::pem_reader_iter(file)
        .next()
        .transpose()
        .map_err(|error| {
            CassieError::Execution(format!(
                "invalid REST TLS private key file ({KEY_FILE_SETTING}): {}",
                pem_error_detail(&error)
            ))
        })?
        .ok_or_else(|| {
            CassieError::Execution(format!(
                "REST TLS private key file ({KEY_FILE_SETTING}) contains no private key"
            ))
        })
}

fn tls_file_error(kind: &str, setting: &str, error: &std::io::Error) -> CassieError {
    let detail = if error.kind() == ErrorKind::NotFound {
        "file not found"
    } else {
        "file could not be read"
    };
    CassieError::Execution(format!(
        "REST TLS {kind} file ({setting}): {detail} ({})",
        error.kind()
    ))
}

struct ReloadingFileResolver {
    certificate_file: String,
    key_file: String,
    certified_key: RwLock<Arc<CertifiedKey>>,
    refresh_at: RwLock<SystemTime>,
    refresh_interval: Duration,
    refresh_gate: Mutex<()>,
}

impl fmt::Debug for ReloadingFileResolver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ReloadingFileResolver")
            .field("refresh_interval", &self.refresh_interval)
            .finish_non_exhaustive()
    }
}

impl ResolvesServerCert for ReloadingFileResolver {
    fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.refresh())
    }
}

struct ReloadingPemResolver {
    certificate_pem: String,
    key_pem: String,
    certified_key: RwLock<Arc<CertifiedKey>>,
    refresh_at: RwLock<SystemTime>,
    refresh_interval: Duration,
    refresh_gate: Mutex<()>,
}

impl fmt::Debug for ReloadingPemResolver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ReloadingPemResolver")
            .field("refresh_interval", &self.refresh_interval)
            .finish_non_exhaustive()
    }
}

impl ResolvesServerCert for ReloadingPemResolver {
    fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.refresh())
    }
}

impl ReloadingPemResolver {
    fn refresh(&self) -> Arc<CertifiedKey> {
        let now = SystemTime::now();
        if self
            .refresh_at
            .read()
            .expect("TLS refresh lock")
            .duration_since(now)
            .is_ok()
        {
            return Arc::clone(&self.certified_key.read().expect("TLS resolver lock"));
        }
        let _guard = self.refresh_gate.lock().expect("TLS refresh gate");
        if self
            .refresh_at
            .read()
            .expect("TLS refresh lock")
            .duration_since(now)
            .is_ok()
        {
            return Arc::clone(&self.certified_key.read().expect("TLS resolver lock"));
        }
        *self.refresh_at.write().expect("TLS refresh lock") = now + self.refresh_interval;
        if let Ok(certified_key) = certified_key_from_pem(&self.certificate_pem, &self.key_pem) {
            let certified_key = Arc::new(certified_key);
            *self.certified_key.write().expect("TLS resolver lock") = Arc::clone(&certified_key);
            certified_key
        } else {
            tracing::warn!("REST TLS refresh rejected an invalid certificate identity");
            Arc::clone(&self.certified_key.read().expect("TLS resolver lock"))
        }
    }
}

impl ReloadingFileResolver {
    fn refresh(&self) -> Arc<CertifiedKey> {
        let now = SystemTime::now();
        if !self.refresh_interval.is_zero()
            && now < *self.refresh_at.read().expect("TLS refresh lock")
        {
            return Arc::clone(&self.certified_key.read().expect("TLS resolver lock"));
        }
        let _guard = self.refresh_gate.lock().expect("TLS refresh gate");
        if !self.refresh_interval.is_zero()
            && now < *self.refresh_at.read().expect("TLS refresh lock")
        {
            return Arc::clone(&self.certified_key.read().expect("TLS resolver lock"));
        }
        *self.refresh_at.write().expect("TLS refresh lock") = now + self.refresh_interval;
        if let (Ok(certificates), Ok(private_key)) = (
            read_certificates(&self.certificate_file),
            read_private_key(&self.key_file),
        ) {
            if let Ok(certified_key) = certified_key(certificates, private_key) {
                let certified_key = Arc::new(certified_key);
                *self.certified_key.write().expect("TLS resolver lock") =
                    Arc::clone(&certified_key);
                return certified_key;
            }
            tracing::warn!("REST TLS refresh rejected an invalid certificate identity");
        } else {
            tracing::warn!("REST TLS refresh could not read the configured certificate");
        }
        Arc::clone(&self.certified_key.read().expect("TLS resolver lock"))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{
        certified_key, load_server_config, read_certificates, read_private_key,
        ReloadingFileResolver,
    };

    fn temporary_paths() -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let directory =
            std::env::temp_dir().join(format!("cassie-rest-tls-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).expect("TLS test directory");
        (
            directory.clone(),
            directory.join("cert.pem"),
            directory.join("key.pem"),
        )
    }

    #[test]
    fn should_load_valid_rest_tls_identity() {
        // Arrange
        let (directory, certificate, key) = temporary_paths();
        let identity = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
            .expect("certificate identity");
        std::fs::write(&certificate, identity.cert.pem()).expect("certificate fixture");
        std::fs::write(&key, identity.signing_key.serialize_pem()).expect("key fixture");

        // Act
        let config = load_server_config(
            Some(certificate.to_str().expect("certificate path")),
            Some(key.to_str().expect("key path")),
            None,
            None,
            30_000,
        )
        .expect("valid identity should load");

        // Assert
        assert!(config.is_some());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn should_load_valid_rest_tls_pem_identity() {
        // Arrange
        let identity = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
            .expect("certificate identity");

        // Act
        let config = load_server_config(
            None,
            None,
            Some(identity.cert.pem().as_str()),
            Some(identity.signing_key.serialize_pem().as_str()),
            30_000,
        )
        .expect("valid PEM identity should load");

        // Assert
        assert!(config.is_some());
    }

    #[test]
    fn should_reject_partial_rest_tls_pem_identity() {
        // Arrange
        let identity = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
            .expect("certificate identity");

        // Act
        let error =
            load_server_config(None, None, Some(identity.cert.pem().as_str()), None, 30_000)
                .expect_err("partial PEM identity should fail closed");

        // Assert
        assert!(error.to_string().contains("PEM"));
        assert!(error.to_string().contains("together"));
    }

    #[test]
    fn should_keep_the_last_good_rest_certificate_when_a_file_refresh_is_invalid() {
        // Arrange
        let directory =
            std::env::temp_dir().join(format!("cassie-rest-tls-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).expect("TLS test directory");
        let certificate = directory.join("cert.pem");
        let key = directory.join("key.pem");
        let identity = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
            .expect("certificate identity");
        std::fs::write(&certificate, identity.cert.pem()).expect("certificate fixture");
        std::fs::write(&key, identity.signing_key.serialize_pem()).expect("key fixture");
        let certified = certified_key(
            read_certificates(certificate.to_str().expect("certificate path"))
                .expect("read certificate"),
            read_private_key(key.to_str().expect("key path")).expect("read key"),
        )
        .expect("certified key");
        let resolver = ReloadingFileResolver {
            certificate_file: certificate.to_string_lossy().to_string(),
            key_file: key.to_string_lossy().to_string(),
            certified_key: std::sync::RwLock::new(Arc::new(certified)),
            refresh_at: std::sync::RwLock::new(std::time::SystemTime::UNIX_EPOCH),
            refresh_interval: std::time::Duration::ZERO,
            refresh_gate: std::sync::Mutex::new(()),
        };
        let before = resolver.refresh();
        let future_refresh = std::time::SystemTime::now() + std::time::Duration::from_hours(24);
        *resolver.refresh_at.write().unwrap() = future_refresh;

        // Act
        std::fs::write(&certificate, b"invalid certificate").expect("invalid certificate write");
        let after = resolver.refresh();

        // Assert
        assert!(Arc::ptr_eq(&before, &after));
        assert_ne!(*resolver.refresh_at.read().unwrap(), future_refresh);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn should_reject_missing_rest_tls_certificate() {
        // Arrange
        let certificate = "/tmp/cassie-missing-rest-cert.pem";
        let key = "/tmp/cassie-missing-rest-key.pem";

        // Act
        let error = load_server_config(Some(certificate), Some(key), None, None, 30_000)
            .expect_err("missing certificate should fail closed");

        // Assert
        assert!(error.to_string().contains("REST TLS"));
        assert!(error.to_string().contains("file not found"));
    }

    #[test]
    fn should_reject_invalid_rest_tls_certificate() {
        // Arrange
        let (directory, certificate, key) = temporary_paths();
        std::fs::write(&certificate, b"not a certificate").expect("certificate fixture");
        std::fs::write(&key, b"not a key").expect("key fixture");

        // Act
        let error = load_server_config(
            Some(certificate.to_str().expect("certificate path")),
            Some(key.to_str().expect("key path")),
            None,
            None,
            30_000,
        )
        .expect_err("invalid certificate should fail closed");

        // Assert
        assert!(error.to_string().contains("REST TLS"));
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn should_reject_empty_rest_tls_certificate_chain() {
        // Arrange
        let (directory, certificate, key) = temporary_paths();
        let identity = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
            .expect("certificate identity");
        std::fs::write(&certificate, b"# no certificate blocks\n").expect("certificate fixture");
        std::fs::write(&key, identity.signing_key.serialize_pem()).expect("key fixture");

        // Act
        let error = load_server_config(
            Some(certificate.to_str().expect("certificate path")),
            Some(key.to_str().expect("key path")),
            None,
            None,
            30_000,
        )
        .expect_err("empty certificate chain should fail closed");

        // Assert
        assert!(error.to_string().contains("contains no certificates"));
        let _ = std::fs::remove_dir_all(directory);
    }
}
