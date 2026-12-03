use std::fmt;
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::ServerConfig;
use time::OffsetDateTime;

use super::{ActiveIdentity, BlockingValidation, ServerTls, ValidatedIdentity};
use crate::app::CassieError;

type ReadIdentity = fn(&str, &str) -> Result<ValidatedIdentity, CassieError>;

pub(crate) fn load_file_tls(
    protocol: &'static str,
    certificate_path: &str,
    key_path: &str,
    interval_ms: u64,
    read_identity: ReadIdentity,
) -> Result<ServerTls, CassieError> {
    let stamp = file_pair_stamp(certificate_path, key_path);
    let candidate = read_identity(certificate_path, key_path)?;
    let identity = Arc::new(ActiveIdentity::new(protocol, candidate));
    let resolver = Arc::new(FileResolver {
        protocol,
        certificate_path: certificate_path.to_owned(),
        key_path: key_path.to_owned(),
        interval: Duration::from_millis(interval_ms),
        read_identity,
        identity: Arc::clone(&identity),
        last_attempt: Mutex::new(Attempt { at: None, stamp }),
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
    fn read(path: &str) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;

        let metadata = fs::metadata(path).ok()?;
        Some(Self {
            length: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            unix: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
        })
    }
}

fn file_pair_stamp(certificate_path: &str, key_path: &str) -> [Option<FileStamp>; 2] {
    [FileStamp::read(certificate_path), FileStamp::read(key_path)]
}

struct Attempt {
    at: Option<Instant>,
    stamp: [Option<FileStamp>; 2],
}

pub(super) struct FileResolver {
    protocol: &'static str,
    certificate_path: String,
    key_path: String,
    interval: Duration,
    read_identity: ReadIdentity,
    identity: Arc<ActiveIdentity>,
    last_attempt: Mutex<Attempt>,
}

impl FileResolver {
    fn refresh(&self, periodic: bool) -> Arc<CertifiedKey> {
        let Ok(mut attempt) = self.last_attempt.try_lock() else {
            return self.identity.key();
        };
        let stamp = file_pair_stamp(&self.certificate_path, &self.key_path);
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
        match (self.read_identity)(&self.certificate_path, &self.key_path) {
            Ok(candidate) if stamp == file_pair_stamp(&self.certificate_path, &self.key_path) => {
                let now = OffsetDateTime::now_utc();
                if periodic {
                    self.identity.install_file_from_worker(candidate, now);
                } else {
                    return self.identity.install(candidate, now);
                }
            }
            Ok(_) => tracing::warn!(
                target: "cassie::tls",
                protocol = self.protocol,
                "TLS identity files changed during refresh"
            ),
            Err(_) => tracing::warn!(
                target: "cassie::tls",
                protocol = self.protocol,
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
