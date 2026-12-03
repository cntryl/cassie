use std::fmt;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant, SystemTime};

use rustls::pki_types::{pem::PemObject as _, CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::ServerConfig;
use time::OffsetDateTime;

use super::{
    pem_error_detail, stage_identity, ActiveIdentity, BlockingValidation, ServerTls,
    ValidatedIdentity,
};
use crate::app::CassieError;

#[derive(Clone, Copy)]
pub(crate) struct FileSettings {
    protocol: &'static str,
    label: &'static str,
    certificate: &'static str,
    key: &'static str,
}

pub(crate) const PGWIRE_FILE_SETTINGS: FileSettings = FileSettings {
    protocol: "pgwire",
    label: "pgwire",
    certificate: "CASSIE_PGWIRE_TLS_CERT_FILE",
    key: "CASSIE_PGWIRE_TLS_KEY_FILE",
};

pub(crate) const REST_FILE_SETTINGS: FileSettings = FileSettings {
    protocol: "rest",
    label: "REST",
    certificate: "CASSIE_REST_TLS_CERT_FILE",
    key: "CASSIE_REST_TLS_KEY_FILE",
};

pub(crate) fn load_file_tls(
    settings: FileSettings,
    certificate_path: &str,
    key_path: &str,
    interval_ms: u64,
) -> Result<ServerTls, CassieError> {
    let paths = FilePaths {
        certificate: certificate_path,
        key: key_path,
    };
    let stamp = paths.stamp();
    let candidate = OpenedPair::open(paths, settings)?.read_checked(paths, settings, stamp)?;
    let identity = Arc::new(ActiveIdentity::new(settings.protocol, candidate));
    let resolver = Arc::new(FileResolver {
        settings,
        certificate_path: certificate_path.to_owned(),
        key_path: key_path.to_owned(),
        interval: Duration::from_millis(interval_ms),
        identity: Arc::clone(&identity),
        last_attempt: Mutex::new(Attempt { at: None, stamp }),
        #[cfg(test)]
        periodic_waiting: Mutex::new(None),
    });
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_cert_resolver(resolver.clone());
    Ok(ServerTls::new(config, identity).with_file(resolver))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    length: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    unix: (u64, u64, i64, i64),
}

impl FileStamp {
    fn from_metadata(metadata: &Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;

        Self {
            length: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            unix: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
        }
    }
}

type PairStamp = [Option<FileStamp>; 2];

#[derive(Clone, Copy)]
struct FilePaths<'a> {
    certificate: &'a str,
    key: &'a str,
}

impl FilePaths<'_> {
    fn stamp(self) -> PairStamp {
        [self.certificate, self.key].map(|path| {
            fs::metadata(path)
                .ok()
                .as_ref()
                .map(FileStamp::from_metadata)
        })
    }
}

struct OpenedPair {
    certificate: OpenedFile,
    key: OpenedFile,
}

impl OpenedPair {
    fn open(paths: FilePaths<'_>, settings: FileSettings) -> Result<Self, CassieError> {
        Ok(Self {
            certificate: OpenedFile::open(
                paths.certificate,
                settings.label,
                "certificate",
                settings.certificate,
            )?,
            key: OpenedFile::open(paths.key, settings.label, "private key", settings.key)?,
        })
    }

    fn stamp(&self) -> PairStamp {
        [Some(self.certificate.stamp), Some(self.key.stamp)]
    }

    fn read_checked(
        &self,
        paths: FilePaths<'_>,
        settings: FileSettings,
        expected: PairStamp,
    ) -> Result<ValidatedIdentity, CassieError> {
        let changed = || {
            CassieError::Execution(format!(
                "{} TLS identity files changed while loading the certificate pair",
                settings.label
            ))
        };
        if expected != self.stamp() {
            return Err(changed());
        }
        let identity = self.decode(settings)?;
        let decoded = [&self.certificate.file, &self.key.file]
            .map(|file| file.metadata().ok().as_ref().map(FileStamp::from_metadata));
        if decoded != expected || paths.stamp() != expected {
            return Err(changed());
        }
        Ok(identity)
    }

    fn decode(&self, settings: FileSettings) -> Result<ValidatedIdentity, CassieError> {
        let protocol = settings.label;
        let cert_setting = settings.certificate;
        let key_setting = settings.key;
        let certificates = CertificateDer::pem_reader_iter(&self.certificate.file)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| {
                CassieError::Execution(format!(
                    "invalid {protocol} TLS certificate file ({cert_setting}): {}",
                    pem_error_detail(&error)
                ))
            })?;
        if certificates.is_empty() {
            return Err(CassieError::Execution(format!(
                "{protocol} TLS certificate file ({cert_setting}) contains no certificates"
            )));
        }
        let private_key = PrivateKeyDer::pem_reader_iter(&self.key.file)
            .next()
            .transpose()
            .map_err(|error| {
                CassieError::Execution(format!(
                    "invalid {protocol} TLS private key file ({key_setting}): {}",
                    pem_error_detail(&error)
                ))
            })?
            .ok_or_else(|| {
                CassieError::Execution(format!(
                    "{protocol} TLS private key file ({key_setting}) contains no private key"
                ))
            })?;
        stage_identity(certificates, &private_key).map_err(|error| {
            CassieError::Execution(format!("invalid {protocol} TLS identity: {error}"))
        })
    }
}

struct OpenedFile {
    file: File,
    stamp: FileStamp,
}

impl OpenedFile {
    fn open(path: &str, protocol: &str, kind: &str, setting: &str) -> Result<Self, CassieError> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;

            // A replaced FIFO must not block before we can validate its type.
            options.custom_flags(libc::O_NONBLOCK);
        }
        let diagnostic = |error: io::Error| {
            let detail = if error.kind() == io::ErrorKind::NotFound {
                "file not found"
            } else {
                "file could not be read"
            };
            CassieError::Execution(format!(
                "{protocol} TLS {kind} file ({setting}): {detail} ({})",
                error.kind()
            ))
        };
        let file = options.open(path).map_err(diagnostic)?;
        let metadata = file.metadata().map_err(diagnostic)?;
        if !metadata.is_file() {
            return Err(CassieError::Execution(format!(
                "{protocol} TLS {kind} file ({setting}) must be a regular file"
            )));
        }
        Ok(Self {
            file,
            stamp: FileStamp::from_metadata(&metadata),
        })
    }
}

struct Attempt {
    at: Option<Instant>,
    stamp: PairStamp,
}

pub(super) struct FileResolver {
    settings: FileSettings,
    certificate_path: String,
    key_path: String,
    interval: Duration,
    identity: Arc<ActiveIdentity>,
    last_attempt: Mutex<Attempt>,
    #[cfg(test)]
    periodic_waiting: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

impl FileResolver {
    fn refresh(&self, periodic: bool) -> Arc<CertifiedKey> {
        self.refresh_with(periodic, OpenedPair::open)
    }

    fn refresh_with(
        &self,
        periodic: bool,
        open: impl FnOnce(FilePaths<'_>, FileSettings) -> Result<OpenedPair, CassieError>,
    ) -> Arc<CertifiedKey> {
        let attempt = match self.last_attempt.try_lock() {
            Err(TryLockError::WouldBlock) if periodic => {
                // Only the background blocking worker waits for an in-flight
                // attempt. Handshakes can use the active identity immediately.
                #[cfg(test)]
                if let Some(waiting) = self.periodic_waiting.lock().unwrap().take() {
                    let _ = waiting.send(());
                }
                self.last_attempt.lock().map_err(TryLockError::Poisoned)
            }
            result => result,
        };
        let Ok(mut attempt) = attempt else {
            return self.identity.key();
        };
        let paths = FilePaths {
            certificate: &self.certificate_path,
            key: &self.key_path,
        };
        let stamp = paths.stamp();
        if !periodic
            && stamp == attempt.stamp
            && attempt
                .at
                .is_some_and(|last| last.elapsed() < self.interval)
        {
            return self.identity.key();
        }
        // Record the pre-read fingerprint. If the pair changes during I/O,
        // the next handshake can still notice the newer generation.
        attempt.at = Some(Instant::now());
        attempt.stamp = stamp;
        match open(paths, self.settings)
            .and_then(|opened| opened.read_checked(paths, self.settings, stamp))
        {
            Ok(candidate) => {
                let now = OffsetDateTime::now_utc();
                if periodic {
                    self.identity.install_file_from_worker(candidate, now);
                } else {
                    return self.identity.install(candidate, now);
                }
            }
            Err(_) => tracing::warn!(
                target: "cassie::tls",
                protocol = self.settings.protocol,
                "TLS file refresh rejected the configured identity"
            ),
        }
        self.identity.key()
    }

    pub(super) fn spawn(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        // A direct zero setting means every handshake may retry. Keep the
        // background grace for that programmatic case.
        let interval = if self.interval.is_zero() {
            Duration::from_secs(30)
        } else {
            self.interval
        };
        let first = tokio::time::sleep(interval);
        tokio::spawn(async move {
            first.await;
            loop {
                let resolver = Arc::clone(&self);
                let mut validation = BlockingValidation(tokio::task::spawn_blocking(move || {
                    resolver.refresh(true);
                }));
                let _ = (&mut validation.0).await;
                tokio::time::sleep(interval).await;
            }
        })
    }
}

impl fmt::Debug for FileResolver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FileResolver")
            .field("refresh_interval", &self.interval)
            .finish_non_exhaustive()
    }
}

impl ResolvesServerCert for FileResolver {
    fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.refresh(false))
    }
}

#[cfg(test)]
mod tests;
