use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{RootCertStore, ServerConfig};
use time::OffsetDateTime;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};

use super::{FilePaths, OpenedPair, PGWIRE_FILE_SETTINGS};
use crate::transport::tls_identity::{client_config_builder, ExpiryObserver, ServerTls};
use cassie_runtime::CassieError;

type Loader = fn(
    Option<&str>,
    Option<&str>,
    Option<&str>,
    Option<&str>,
    u64,
) -> Result<Option<ServerTls>, CassieError>;

const LOADERS: [Loader; 2] = [
    crate::pgwire::tls::load_server_config,
    crate::rest::tls::load_server_config,
];
const INTERVAL_MS: u64 = 3_600_000;

#[test]
fn should_refresh_a_file_identity_without_a_tls_handshake() {
    // Arrange
    let initial = identity(2040);
    let replacement = identity(2041);
    runtime().block_on(async {
        tokio::time::pause();
        for loader in LOADERS {
            let files = IdentityFiles::new(&initial);
            let tls = files.load(loader);
            let active = tls.active_for_test();
            let (_config, _observer) = ExpiryObserver::start(Some(tls), OffsetDateTime::now_utc());
            assert_eq!(active.key().cert[0], *initial.cert.der());
            assert_eq!(active.expires_at(), rcgen::date_time_ymd(2040, 1, 1));

            // Act
            files.replace(&replacement);
            // Tokio rounds deadlines up to the next millisecond tick.
            tokio::time::advance(Duration::from_millis(INTERVAL_MS + 1)).await;
            let started = Instant::now();
            while active.key().cert[0] != *replacement.cert.der() {
                assert!(
                    started.elapsed() < Duration::from_secs(3),
                    "idle reload completed"
                );
                tokio::task::yield_now().await;
            }

            // Assert
            assert_eq!(active.key().cert[0], *replacement.cert.der());
            assert_eq!(active.expires_at(), rcgen::date_time_ymd(2041, 1, 1));
        }
    });
}

#[test]
fn should_complete_a_periodic_refresh_after_lock_contention() {
    // Arrange
    let initial = identity(2040);
    let replacement = identity(2041);
    runtime().block_on(async {
        let files = IdentityFiles::new(&initial);
        let tls = files.load(LOADERS[0]);
        let active = tls.active_for_test();
        let resolver = tls.file_for_test();
        let (_config, _observer) = ExpiryObserver::start(Some(tls), OffsetDateTime::now_utc());
        let (held, acquired) = tokio::sync::oneshot::channel();
        let (release, retain) = std::sync::mpsc::channel();
        let holder = Arc::clone(&resolver);
        let hang_guard = Duration::from_secs(3);
        let handshake = tokio::task::spawn_blocking(move || {
            let _attempt = holder.last_attempt.lock().unwrap();
            held.send(()).unwrap();
            let _ = retain.recv_timeout(hang_guard);
        });
        tokio::time::timeout(hang_guard, acquired)
            .await
            .unwrap()
            .unwrap();
        let (waiting, contended) = tokio::sync::oneshot::channel();
        *resolver.periodic_waiting.lock().unwrap() = Some(waiting);
        files.replace(&replacement);

        // Act
        let worker = Arc::clone(&resolver);
        let periodic = tokio::task::spawn_blocking(move || worker.refresh(true));
        tokio::time::timeout(hang_guard, contended)
            .await
            .unwrap()
            .unwrap();
        let during = resolver.refresh_with(false, |_, _| {
            panic!("handshake cannot open files while the gate is held")
        });
        release.send(()).unwrap();
        let updated = tokio::time::timeout(hang_guard, periodic)
            .await
            .unwrap()
            .unwrap();
        handshake.await.unwrap();

        // Assert
        assert_eq!(during.cert[0], *initial.cert.der());
        assert_eq!(updated.cert[0], *replacement.cert.der());
        assert_eq!(active.expires_at(), rcgen::date_time_ymd(2041, 1, 1));
    });
}

#[test]
fn should_pick_up_file_changes_on_a_full_handshake_before_the_interval() {
    // Arrange
    let initial = identity(2040);
    let replacement = identity(2041);
    runtime().block_on(async {
        for loader in LOADERS {
            let files = IdentityFiles::new(&initial);
            let tls = files.load(loader);
            let active = tls.active_for_test();
            let resolver = tls.file_for_test();
            let (config, _observer) = ExpiryObserver::start(Some(tls), OffsetDateTime::now_utc());
            let config = config.unwrap();
            let roots = [initial.cert.der(), replacement.cert.der()];
            assert_eq!(handshake(&config, roots).await, *initial.cert.der());
            let original_stamp = resolver.last_attempt.lock().unwrap().stamp;

            // Act
            replace(&files.certificate, "invalid certificate\n");
            let after_invalid = handshake(&config, roots).await;
            let invalid_stamp = resolver.last_attempt.lock().unwrap().stamp;
            files.replace_certificate(&replacement);
            let after_mismatch = handshake(&config, roots).await;
            let expiry_after_mismatch = active.expires_at();
            files.replace_key(&replacement);
            let after_replacement = handshake(&config, roots).await;

            // Assert
            assert!(
                invalid_stamp != original_stamp,
                "a handshake attempted the invalid file"
            );
            assert_eq!(after_invalid, *initial.cert.der());
            assert_eq!(after_mismatch, *initial.cert.der());
            assert_eq!(expiry_after_mismatch, rcgen::date_time_ymd(2040, 1, 1));
            assert_eq!(after_replacement, *replacement.cert.der());
            assert_eq!(active.expires_at(), rcgen::date_time_ymd(2041, 1, 1));
        }
    });
}

#[test]
fn should_discard_a_file_refresh_after_listener_shutdown() {
    // Arrange
    let initial = identity(2040);
    let replacement = identity(2041);
    runtime().block_on(async {
        let files = IdentityFiles::new(&initial);
        let tls = files.load(LOADERS[0]);
        let resolver = tls.file_for_test();
        let active = tls.active_for_test();
        let (_config, observer) = ExpiryObserver::start(Some(tls), OffsetDateTime::now_utc());
        let initial_key = active.key();
        drop(observer);
        files.replace(&replacement);

        // Act
        let chosen = tokio::task::spawn_blocking(move || resolver.refresh(true))
            .await
            .unwrap();

        // Assert
        assert!(Arc::ptr_eq(&chosen, &initial_key));
        assert_eq!(active.expires_at(), rcgen::date_time_ymd(2040, 1, 1));
    });
}

#[cfg(unix)]
#[test]
fn should_reject_a_pair_opened_during_a_temporary_symlink_pivot() {
    // Arrange
    let initial = identity(2040);
    let replacement = identity(2041);
    let files_a = IdentityFiles::new(&initial);
    let files_b = IdentityFiles::new(&replacement);
    let aliases = IdentityFiles::new(&initial);
    aliases.link_to(&files_a);
    runtime().block_on(async {
        let tls = aliases.load(LOADERS[0]);
        let active = tls.active_for_test();
        let resolver = tls.file_for_test();
        let (_config, _observer) = ExpiryObserver::start(Some(tls), OffsetDateTime::now_utc());
        let intended = aliases.paths().stamp();
        let alternate = files_b.paths().stamp();
        assert!(intended != alternate);
        let before = active.key();

        // Act
        let chosen = tokio::task::spawn_blocking(move || {
            resolver.refresh_with(true, |paths, settings| {
                aliases.link_to(&files_b);
                let files = OpenedPair::open(paths, settings).unwrap();
                aliases.link_to(&files_a);
                assert!(
                    files.stamp() == alternate,
                    "the open handles refer to the alternate pair"
                );
                assert!(
                    paths.stamp() == intended,
                    "the configured paths already returned to the intended pair"
                );
                Ok(files)
            })
        })
        .await
        .unwrap();

        // Assert
        assert!(Arc::ptr_eq(&chosen, &before));
        assert_eq!(active.expires_at(), rcgen::date_time_ymd(2040, 1, 1));
    });
}

#[cfg(unix)]
#[test]
fn should_recover_after_rejecting_a_nonregular_tls_descriptor() {
    // Arrange
    let initial = identity(2040);
    let replacement = identity(2041);
    runtime().block_on(async {
        let files = IdentityFiles::new(&initial);
        let tls = files.load(LOADERS[0]);
        let active = tls.active_for_test();
        let resolver = tls.file_for_test();
        let (_config, _observer) = ExpiryObserver::start(Some(tls), OffsetDateTime::now_utc());
        let before = active.key();
        std::fs::remove_file(&files.certificate).unwrap();
        std::fs::create_dir(&files.certificate).unwrap();

        // Act
        let rejected = OpenedPair::open(files.paths(), PGWIRE_FILE_SETTINGS);
        let retained = resolver.refresh(true);
        std::fs::remove_dir(&files.certificate).unwrap();
        files.replace(&replacement);
        let recovered = resolver.refresh(true);

        // Assert
        let Err(error) = rejected else {
            panic!("a directory is not a certificate file");
        };
        let diagnostic = error.to_string();
        assert!(diagnostic.contains("CASSIE_PGWIRE_TLS_CERT_FILE"));
        assert!(diagnostic.contains("must be a regular file"));
        assert!(!diagnostic.contains(files.certificate.to_str().unwrap()));
        assert!(Arc::ptr_eq(&retained, &before));
        assert_eq!(recovered.cert[0], *replacement.cert.der());
        assert_eq!(active.expires_at(), rcgen::date_time_ymd(2041, 1, 1));
    });
}

#[test]
fn should_reject_in_place_changes_to_an_opened_tls_pair() {
    // Arrange
    let initial = identity(2040);
    let replacement = identity(2041);
    let files = IdentityFiles::new(&initial);
    let paths = files.paths();
    let intended = paths.stamp();
    let opened = OpenedPair::open(paths, PGWIRE_FILE_SETTINGS).unwrap();
    assert!(opened.stamp() == intended);

    // Act
    std::fs::write(&files.certificate, replacement.cert.pem()).unwrap();
    std::fs::write(&files.key, replacement.signing_key.serialize_pem()).unwrap();
    let chosen = opened.read_checked(paths, PGWIRE_FILE_SETTINGS, intended);

    // Assert
    let Err(error) = chosen else {
        panic!("a concurrently changed file pair must be rejected");
    };
    assert!(error.to_string().contains("files changed while loading"));
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn identity(expiry_year: i32) -> rcgen::CertifiedKey<rcgen::KeyPair> {
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    params.not_after = rcgen::date_time_ymd(expiry_year, 1, 1);
    rcgen::CertifiedKey {
        cert: params.self_signed(&key).unwrap(),
        signing_key: key,
    }
}

async fn handshake(
    config: &Arc<ServerConfig>,
    roots: [&CertificateDer<'static>; 2],
) -> CertificateDer<'static> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut trust = RootCertStore::empty();
    for root in roots {
        trust.add(root.clone()).unwrap();
    }
    let client = client_config_builder()
        .with_root_certificates(trust)
        .with_no_client_auth();
    let acceptor = TlsAcceptor::from(Arc::clone(config));
    let connector = TlsConnector::from(Arc::new(client));
    let client = async {
        let socket = TcpStream::connect(address).await.unwrap();
        connector
            .connect(ServerName::try_from("localhost").unwrap(), socket)
            .await
            .unwrap()
    };
    let server = async {
        let (socket, _) = listener.accept().await.unwrap();
        acceptor.accept(socket).await.unwrap()
    };
    let (client, _server) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(client, server)
    })
    .await
    .expect("TLS handshake completed");
    client.get_ref().1.peer_certificates().unwrap()[0].clone()
}

struct IdentityFiles {
    directory: PathBuf,
    certificate: PathBuf,
    key: PathBuf,
}

impl IdentityFiles {
    fn new(identity: &rcgen::CertifiedKey<rcgen::KeyPair>) -> Self {
        let directory =
            std::env::temp_dir().join(format!("cassie-file-tls-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let files = Self {
            certificate: directory.join("cert.pem"),
            key: directory.join("key.pem"),
            directory,
        };
        files.replace(identity);
        files
    }

    fn load(&self, loader: Loader) -> ServerTls {
        loader(
            self.certificate.to_str(),
            self.key.to_str(),
            None,
            None,
            INTERVAL_MS,
        )
        .unwrap()
        .unwrap()
    }

    fn replace(&self, identity: &rcgen::CertifiedKey<rcgen::KeyPair>) {
        self.replace_certificate(identity);
        self.replace_key(identity);
    }

    fn replace_certificate(&self, identity: &rcgen::CertifiedKey<rcgen::KeyPair>) {
        replace(&self.certificate, &identity.cert.pem());
    }

    fn replace_key(&self, identity: &rcgen::CertifiedKey<rcgen::KeyPair>) {
        replace(&self.key, &identity.signing_key.serialize_pem());
    }

    fn paths(&self) -> FilePaths<'_> {
        FilePaths {
            certificate: self.certificate.to_str().unwrap(),
            key: self.key.to_str().unwrap(),
        }
    }

    #[cfg(unix)]
    fn link_to(&self, target: &Self) {
        for (alias, target) in [
            (&self.certificate, &target.certificate),
            (&self.key, &target.key),
        ] {
            let staged = alias.with_extension("link");
            std::os::unix::fs::symlink(target, &staged).unwrap();
            std::fs::rename(staged, alias).unwrap();
        }
    }
}

impl Drop for IdentityFiles {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn replace(path: &Path, pem: &str) {
    let staged = path.with_extension("next");
    // Unix atomically replaced files keep the same length; the new inode
    // makes detection independent of file clock resolution.
    let previous = std::fs::metadata(path).map_or(4095, |metadata| metadata.len());
    let bytes = if cfg!(unix) {
        4096
    } else {
        usize::try_from(previous + 1).unwrap()
    };
    let padded = format!("{pem}\n{}", "#".repeat(bytes - pem.len() - 1));
    std::fs::write(&staged, padded).unwrap();
    std::fs::rename(staged, path).unwrap();
}
